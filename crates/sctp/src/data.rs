//! DATA, SACK and FORWARD-TSN handling, DCEP dispatch and the outbound queues.

use std::sync::atomic::Ordering;

use crate::assoc::{SctpState, TxChunk, RX_OOO_DATA_CAP, SCTP_RX_OOO_MASK, SCTP_TX_MASK};
use crate::*;

const MAX_PAYLOAD_U32: u32 = SCTP_MAX_CHUNK_PAYLOAD as u32;

impl Sctp {
    fn advance_in_ssn(&mut self, stream_id: u16, completed_ssn: u16) {
        let cur = &mut self.in_ssn[(stream_id % SCTP_MAX_STREAMS) as usize];
        let next = completed_ssn.wrapping_add(1);
        if (next.wrapping_sub(*cur) as i16) > 0 {
            *cur = next;
        }
    }

    pub(crate) fn send_sack(&mut self, cb: &mut dyn SctpCallbacks) {
        if !self.has_peer_tsn || self.state != SctpState::Established {
            return;
        }
        let mut gap_starts = [0u16; 32];
        let mut gap_ends = [0u16; 32];
        let mut gap_count: u16 = 0;

        let mut in_gap = false;
        for d in 1..SCTP_RX_OOO_SLOTS {
            let tsn = self.peer_cum_tsn.wrapping_add(d);
            let slot = &self.rx_ooo[(tsn & SCTP_RX_OOO_MASK) as usize];
            let present = slot.valid && slot.tsn == tsn;
            if present && !in_gap {
                if gap_count < 32 {
                    gap_starts[gap_count as usize] = d as u16;
                    gap_ends[gap_count as usize] = d as u16;
                    in_gap = true;
                }
            } else if present && in_gap {
                gap_ends[gap_count as usize] = d as u16;
            } else if !present && in_gap {
                gap_count += 1;
                in_gap = false;
            }
        }
        if in_gap {
            gap_count += 1;
        }

        let dup_count = self.dup_tsn_count as u16;
        let clen = 16 + gap_count as usize * 4 + dup_count as usize * 4;
        let mut chunk = [0u8; 16 + 32 * 4 + 8 * 4];
        chunk[0] = SCTP_CHUNK_SACK;
        chunk[1] = 0;
        wr_be16(&mut chunk[2..], clen as u16);
        wr_be32(&mut chunk[4..], self.peer_cum_tsn);
        let rwnd = if self.rx_msg_len < (SCTP_DEFAULT_RWND - 65536) as usize {
            SCTP_DEFAULT_RWND - self.rx_msg_len as u32
        } else {
            65536
        };
        wr_be32(&mut chunk[8..], rwnd);
        wr_be16(&mut chunk[12..], gap_count);
        wr_be16(&mut chunk[14..], dup_count);

        let mut off = 16usize;
        for i in 0..gap_count as usize {
            wr_be16(&mut chunk[off..], gap_starts[i]);
            wr_be16(&mut chunk[off + 2..], gap_ends[i]);
            off += 4;
        }
        for i in 0..dup_count as usize {
            wr_be32(&mut chunk[off..], self.dup_tsns[i]);
            off += 4;
        }

        self.dup_tsn_count = 0;
        self.rx_unacked_pkts = 0;
        self.sack_pending = false;
        let _ = self.send_raw_packet(cb, self.peer_vtag, &chunk[..clen]);
    }

    pub(crate) fn send_data_chunk(&self, cb: &mut dyn SctpCallbacks, c: &TxChunk) -> i32 {
        let mut chunk = [0u8; 16 + SCTP_MAX_CHUNK_PAYLOAD + 4];
        let clen = 16 + c.len as usize;
        let padded = (clen + 3) & !3;

        chunk[0] = SCTP_CHUNK_DATA;
        chunk[1] = c.flags;
        wr_be16(&mut chunk[2..], clen as u16);
        wr_be32(&mut chunk[4..], c.tsn);
        wr_be16(&mut chunk[8..], c.stream_id);
        wr_be16(&mut chunk[10..], c.stream_seq);
        wr_be32(&mut chunk[12..], c.ppid);
        chunk[16..clen].copy_from_slice(&c.data[..c.len as usize]);
        self.send_raw_packet(cb, self.peer_vtag, &chunk[..padded])
    }

    pub(crate) fn flush_tx(&mut self, now_ms: u64, cb: &mut dyn SctpCallbacks) {
        if self.state != SctpState::Established {
            return;
        }

        let mut limit = self.cwnd;
        if self.peer_a_rwnd < limit {
            limit = self.peer_a_rwnd;
        }

        while self.tx_next_send != self.tx_head {
            let i = (self.tx_next_send & SCTP_TX_MASK) as usize;
            let clen = self.tx_chunks[i].len as u32;
            if self.peer_a_rwnd == 0 {
                // RFC 9260 6.1: zero-window probe, at most one packet in flight.
                if self.flight_bytes > 0 {
                    break;
                }
            } else if self.flight_bytes > 0 && self.flight_bytes.wrapping_add(clen) > limit {
                break;
            }
            let rc = self.send_data_chunk(cb, &self.tx_chunks[i]);
            if rc <= 0 {
                break;
            }
            let c = &mut self.tx_chunks[i];
            c.sent = true;
            c.send_ms = now_ms;
            self.flight_bytes = self.flight_bytes.wrapping_add(clen);
            self.tx_next_send = self.tx_next_send.wrapping_add(1);
            if !self.t3_active {
                self.t3_active = true;
                self.t3_expire_ms = now_ms.wrapping_add(self.rto_ms);
            }
            if self.peer_a_rwnd == 0 {
                break; // sent the single zero-window probe
            }
        }
    }

    pub(crate) fn enqueue_chunks(
        &mut self,
        stream_id: u16,
        mut ppid: u32,
        data: &[u8],
        now_ms: u64,
        cb: &mut dyn SctpCallbacks,
    ) -> Result<(), SctpError> {
        if data.len() > SCTP_MAX_MSG_SIZE {
            return Err(SctpError::MessageTooLarge);
        }
        let zero_byte = [0u8; 1];
        let mut data = data;
        if data.is_empty() {
            // RFC 8831 6.6: an empty message is one zero byte with PPID 56/57.
            data = &zero_byte;
            if ppid == SCTP_PPID_STRING {
                ppid = SCTP_PPID_STRING_EMPTY;
            } else if ppid == SCTP_PPID_BINARY {
                ppid = SCTP_PPID_BINARY_EMPTY;
            }
        }
        let len = data.len();

        let n_chunks = len.div_ceil(SCTP_MAX_CHUNK_PAYLOAD) as u32;
        let used = self.tx_head.wrapping_sub(self.tx_tail);
        if used + n_chunks > SCTP_TX_WINDOW {
            return Err(SctpError::RingFull);
        }

        let ssn_slot = &mut self.out_ssn[(stream_id % SCTP_MAX_STREAMS) as usize];
        let ssn = *ssn_slot;
        *ssn_slot = ssn.wrapping_add(1);
        let mut off = 0usize;
        for i in 0..n_chunks {
            let rem = len - off;
            let clen = rem.min(SCTP_MAX_CHUNK_PAYLOAD);
            let tsn = self.next_tsn;
            self.next_tsn = self.next_tsn.wrapping_add(1);
            let c = &mut self.tx_chunks[(self.tx_head & SCTP_TX_MASK) as usize];
            c.tsn = tsn;
            c.ppid = ppid;
            c.stream_id = stream_id;
            c.stream_seq = ssn;
            c.len = clen as u16;
            c.flags = 0;
            if i == 0 {
                c.flags |= SCTP_DATA_FLAG_B;
            }
            if i + 1 == n_chunks {
                c.flags |= SCTP_DATA_FLAG_E;
            }
            c.sent = false;
            c.sacked = 0;
            c.miss_indications = 0;
            c.send_ms = 0;
            c.data[..clen].copy_from_slice(&data[off..off + clen]);
            self.tx_head = self.tx_head.wrapping_add(1);
            off += clen;
        }

        self.flush_tx(now_ms, cb);
        Ok(())
    }

    pub(crate) fn drain_user_queue(&mut self, now_ms: u64, cb: &mut dyn SctpCallbacks) {
        if self.state != SctpState::Established {
            return;
        }

        loop {
            {
                let mut q = self.shared.lock_queue();
                if q.msg_tail == q.msg_head {
                    break;
                }
                let desc = q.msgs[(q.msg_tail % SCTP_TX_MSG_RING_CAP) as usize];

                let eff_len = if desc.len == 0 { 1 } else { desc.len };
                let n_chunks = eff_len.div_ceil(MAX_PAYLOAD_U32);
                let used = self.tx_head.wrapping_sub(self.tx_tail);
                if used + n_chunks > SCTP_TX_WINDOW {
                    break;
                }

                // Copy straight from the circular buffer into the chunk ring under the lock.
                let ssn_slot = &mut self.out_ssn[(desc.stream_id % SCTP_MAX_STREAMS) as usize];
                let ssn = *ssn_slot;
                *ssn_slot = ssn.wrapping_add(1);
                let ppid = desc.ppid;
                if desc.len == 0 {
                    let tsn = self.next_tsn;
                    self.next_tsn = self.next_tsn.wrapping_add(1);
                    let c = &mut self.tx_chunks[(self.tx_head & SCTP_TX_MASK) as usize];
                    c.tsn = tsn;
                    c.ppid = if ppid == SCTP_PPID_STRING {
                        SCTP_PPID_STRING_EMPTY
                    } else {
                        ppid
                    };
                    c.stream_id = desc.stream_id;
                    c.stream_seq = ssn;
                    c.len = 1;
                    c.flags = SCTP_DATA_FLAG_B | SCTP_DATA_FLAG_E;
                    c.sent = false;
                    c.sacked = 0;
                    c.miss_indications = 0;
                    c.send_ms = 0;
                    c.data[0] = 0;
                    self.tx_head = self.tx_head.wrapping_add(1);
                } else {
                    let mut off = 0u32;
                    for i in 0..n_chunks {
                        let rem = desc.len - off;
                        let clen = rem.min(MAX_PAYLOAD_U32);
                        let tsn = self.next_tsn;
                        self.next_tsn = self.next_tsn.wrapping_add(1);
                        let c = &mut self.tx_chunks[(self.tx_head & SCTP_TX_MASK) as usize];
                        c.tsn = tsn;
                        c.ppid = ppid;
                        c.stream_id = desc.stream_id;
                        c.stream_seq = ssn;
                        c.len = clen as u16;
                        c.flags = 0;
                        if i == 0 {
                            c.flags |= SCTP_DATA_FLAG_B;
                        }
                        if i + 1 == n_chunks {
                            c.flags |= SCTP_DATA_FLAG_E;
                        }
                        c.sent = false;
                        c.sacked = 0;
                        c.miss_indications = 0;
                        c.send_ms = 0;

                        let bpos =
                            (desc.buf_offset.wrapping_add(off) % SCTP_TX_MSG_BUF_CAP) as usize;
                        let first = SCTP_TX_MSG_BUF_CAP as usize - bpos;
                        let clen = clen as usize;
                        if first >= clen {
                            c.data[..clen].copy_from_slice(&q.buf[bpos..bpos + clen]);
                        } else {
                            c.data[..first].copy_from_slice(&q.buf[bpos..bpos + first]);
                            c.data[first..clen].copy_from_slice(&q.buf[..clen - first]);
                        }
                        self.tx_head = self.tx_head.wrapping_add(1);
                        off += clen as u32;
                    }
                }

                q.buf_tail = q.buf_tail.wrapping_add(desc.len);
                q.msg_tail = q.msg_tail.wrapping_add(1);
            }

            self.flush_tx(now_ms, cb);
        }
    }

    fn dispatch_message(
        &mut self,
        stream_id: u16,
        ppid: u32,
        data: &[u8],
        now_ms: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        let len = data.len();
        if ppid == SCTP_PPID_DCEP {
            if len >= 12 && data[0] == DCEP_TYPE_OPEN {
                let label_len = rd_be16(&data[8..]) as usize;
                let proto_len = rd_be16(&data[10..]) as usize;
                if 12 + label_len + proto_len <= len {
                    let copy_n = label_len.min(127);
                    let raw = &data[12..12 + copy_n];
                    let label = match raw.iter().position(|&b| b == 0) {
                        Some(n) => &raw[..n],
                        None => raw,
                    };

                    if label != b"mouse" {
                        if !self.shared.dc_open.load(Ordering::Acquire) || label == b"input" {
                            self.shared.dc_stream_id.store(stream_id, Ordering::Release);
                        }
                        self.shared.dc_open.store(true, Ordering::Release);
                    }

                    let ack = [DCEP_TYPE_ACK];
                    let _ = self.enqueue_chunks(stream_id, SCTP_PPID_DCEP, &ack, now_ms, cb);

                    cb.on_dc_open(stream_id, label);
                }
            } else if len >= 1 && data[0] == DCEP_TYPE_ACK {
                if !self.shared.dc_open.load(Ordering::Acquire) {
                    self.shared.dc_stream_id.store(stream_id, Ordering::Release);
                }
                self.shared.dc_open.store(true, Ordering::Release);
            }
            return;
        }

        if ppid == SCTP_PPID_STRING || ppid == SCTP_PPID_BINARY {
            cb.on_dc_message(stream_id, ppid, data);
        } else if ppid == SCTP_PPID_STRING_EMPTY || ppid == SCTP_PPID_BINARY_EMPTY {
            cb.on_dc_message(stream_id, ppid, &[]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_ordered_chunk(
        &mut self,
        stream_id: u16,
        stream_seq: u16,
        ppid: u32,
        flags: u8,
        payload: &[u8],
        now_ms: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        let is_u = flags & SCTP_DATA_FLAG_U != 0;
        let is_b = flags & SCTP_DATA_FLAG_B != 0;
        let is_e = flags & SCTP_DATA_FLAG_E != 0;

        if is_b && is_e {
            // Fast path: unfragmented single-chunk message.
            if !is_u {
                self.advance_in_ssn(stream_id, stream_seq);
            }
            self.dispatch_message(stream_id, ppid, payload, now_ms, cb);
            return;
        }

        if is_b {
            self.rx_msg_in_progress = true;
            self.rx_msg_stream_id = stream_id;
            self.rx_msg_stream_seq = stream_seq;
            self.rx_msg_ppid = ppid;
            self.rx_msg_len = 0;
        } else if !self.rx_msg_in_progress
            || stream_id != self.rx_msg_stream_id
            || (!is_u && stream_seq != self.rx_msg_stream_seq)
        {
            self.rx_msg_in_progress = false;
            self.rx_msg_len = 0;
            return;
        }
        if self.rx_msg_len + payload.len() > SCTP_MAX_MSG_SIZE {
            self.rx_msg_in_progress = false;
            self.rx_msg_len = 0;
            return;
        }
        if !payload.is_empty() {
            let at = self.rx_msg_len;
            self.rx_msg_buf[at..at + payload.len()].copy_from_slice(payload);
            self.rx_msg_len += payload.len();
        }

        if is_e {
            let total = self.rx_msg_len;
            let sid = self.rx_msg_stream_id;
            let sseq = self.rx_msg_stream_seq;
            let mppid = self.rx_msg_ppid;
            self.rx_msg_in_progress = false;
            self.rx_msg_len = 0;
            if !is_u {
                self.advance_in_ssn(sid, sseq);
            }
            let buf = std::mem::take(&mut self.rx_msg_buf);
            self.dispatch_message(sid, mppid, &buf[..total], now_ms, cb);
            self.rx_msg_buf = buf;
        }
    }

    fn release_stream_ooo(&mut self, stream_id: u16, now_ms: u64, cb: &mut dyn SctpCallbacks) {
        if stream_id >= SCTP_MAX_STREAMS || self.rx_msg_in_progress {
            return;
        }
        let mut tmp = [0u8; RX_OOO_DATA_CAP];
        loop {
            let mut progressed = false;
            for k in 1..SCTP_RX_OOO_SLOTS {
                let t = self.peer_cum_tsn.wrapping_add(k);
                let si = (t & SCTP_RX_OOO_MASK) as usize;
                let s = &self.rx_ooo[si];
                if !s.valid || s.delivered || s.tsn != t {
                    continue;
                }
                if s.stream_id != stream_id
                    || s.flags & SCTP_DATA_FLAG_U != 0
                    || s.flags & SCTP_DATA_FLAG_B == 0
                    || s.flags & SCTP_DATA_FLAG_E == 0
                {
                    continue;
                }
                if s.stream_seq == self.in_ssn[stream_id as usize] {
                    let ppid = s.ppid;
                    let len = s.len as usize;
                    tmp[..len].copy_from_slice(&s.data[..len]);
                    self.in_ssn[stream_id as usize] =
                        self.in_ssn[stream_id as usize].wrapping_add(1);
                    let s = &mut self.rx_ooo[si];
                    s.delivered = true;
                    s.len = 0;
                    self.dispatch_message(stream_id, ppid, &tmp[..len], now_ms, cb);
                    progressed = true;
                    if self.rx_msg_in_progress {
                        return;
                    }
                }
            }
            if !progressed {
                break;
            }
        }
    }

    fn drain_rx_ooo(&mut self, now_ms: u64, cb: &mut dyn SctpCallbacks) {
        let mut ordered_streams: u64 = 0;
        let mut tmp = [0u8; RX_OOO_DATA_CAP];
        loop {
            let next_tsn = self.peer_cum_tsn.wrapping_add(1);
            let slot = &mut self.rx_ooo[(next_tsn & SCTP_RX_OOO_MASK) as usize];
            if !slot.valid || slot.tsn != next_tsn {
                break;
            }
            let was_delivered = slot.delivered;
            let sflags = slot.flags;
            let sid = slot.stream_id;
            let sseq = slot.stream_seq;
            let sppid = slot.ppid;
            let slen = slot.len as usize;
            slot.valid = false;
            slot.delivered = false;
            if !was_delivered {
                tmp[..slen].copy_from_slice(&slot.data[..slen]);
            }
            self.peer_cum_tsn = next_tsn;
            if !was_delivered {
                self.deliver_ordered_chunk(sid, sseq, sppid, sflags, &tmp[..slen], now_ms, cb);
                if sflags & SCTP_DATA_FLAG_U == 0 && sid < SCTP_MAX_STREAMS {
                    ordered_streams |= 1u64 << sid;
                }
            }
        }
        if ordered_streams != 0 {
            let mut sid = 0u16;
            while sid < SCTP_MAX_STREAMS && ordered_streams != 0 {
                if ordered_streams & (1u64 << sid) != 0 {
                    ordered_streams &= !(1u64 << sid);
                    self.release_stream_ooo(sid, now_ms, cb);
                }
                sid += 1;
            }
        }
    }

    pub(crate) fn handle_data(
        &mut self,
        flags: u8,
        body: &[u8],
        now_ms: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        if self.state != SctpState::Established || body.len() < 12 {
            return;
        }
        let tsn = rd_be32(&body[0..]);
        let stream_id = rd_be16(&body[4..]);
        let stream_seq = rd_be16(&body[6..]);
        let ppid = rd_be32(&body[8..]);
        let payload = &body[12..];
        let payload_len = payload.len();

        if !self.has_peer_tsn {
            self.peer_cum_tsn = tsn.wrapping_sub(1);
            self.has_peer_tsn = true;
        }

        if tsn_le(tsn, self.peer_cum_tsn) {
            // Duplicate TSN.
            if self.dup_tsn_count < 8 {
                self.dup_tsns[self.dup_tsn_count] = tsn;
                self.dup_tsn_count += 1;
            }
            self.send_sack(cb);
            return;
        }

        let diff = tsn.wrapping_sub(self.peer_cum_tsn);
        if diff == 1 {
            self.peer_cum_tsn = tsn;
            self.deliver_ordered_chunk(stream_id, stream_seq, ppid, flags, payload, now_ms, cb);
            // Drain contiguous out-of-order buffered chunks.
            self.drain_rx_ooo(now_ms, cb);
            if flags & SCTP_DATA_FLAG_U == 0 && stream_id < SCTP_MAX_STREAMS {
                self.release_stream_ooo(stream_id, now_ms, cb);
            }

            self.rx_unacked_pkts = self.rx_unacked_pkts.wrapping_add(1);
            if self.rx_unacked_pkts >= 2 {
                self.send_sack(cb);
            } else if !self.sack_pending {
                self.sack_pending = true;
                self.sack_expire_ms = now_ms.wrapping_add(20);
            }
        } else if diff < SCTP_RX_OOO_SLOTS {
            let si = (tsn & SCTP_RX_OOO_MASK) as usize;
            let ube = SCTP_DATA_FLAG_U | SCTP_DATA_FLAG_B | SCTP_DATA_FLAG_E;
            let be = SCTP_DATA_FLAG_B | SCTP_DATA_FLAG_E;
            if self.rx_ooo[si].valid && self.rx_ooo[si].tsn == tsn {
                if self.dup_tsn_count < 8 {
                    self.dup_tsns[self.dup_tsn_count] = tsn;
                    self.dup_tsn_count += 1;
                }
            } else if flags & ube == ube {
                // Fast path A: unordered single fragment delivered immediately.
                let slot = &mut self.rx_ooo[si];
                slot.valid = true;
                slot.delivered = true;
                slot.tsn = tsn;
                slot.len = 0;
                self.dispatch_message(stream_id, ppid, payload, now_ms, cb);
            } else if flags & SCTP_DATA_FLAG_U == 0
                && flags & be == be
                && !self.rx_msg_in_progress
                && stream_id < SCTP_MAX_STREAMS
                && stream_seq == self.in_ssn[stream_id as usize]
            {
                // Fast path B: ordered single fragment on an independent stream.
                self.in_ssn[stream_id as usize] = self.in_ssn[stream_id as usize].wrapping_add(1);
                let slot = &mut self.rx_ooo[si];
                slot.valid = true;
                slot.delivered = true;
                slot.tsn = tsn;
                slot.len = 0;
                self.dispatch_message(stream_id, ppid, payload, now_ms, cb);
                self.release_stream_ooo(stream_id, now_ms, cb);
            } else if payload_len <= RX_OOO_DATA_CAP {
                let slot = &mut self.rx_ooo[si];
                slot.valid = true;
                slot.delivered = false;
                slot.tsn = tsn;
                slot.stream_id = stream_id;
                slot.stream_seq = stream_seq;
                slot.ppid = ppid;
                slot.flags = flags;
                slot.len = payload_len as u16;
                slot.data[..payload_len].copy_from_slice(payload);
            }
            // Immediate SACK on out-of-order arrival to trigger fast retransmit.
            self.send_sack(cb);
        } else {
            // Outside the receive window: SACK with the current cumulative TSN.
            self.send_sack(cb);
        }
    }

    pub(crate) fn handle_forward_tsn(
        &mut self,
        body: &[u8],
        now_ms: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        if self.state != SctpState::Established || body.len() < 4 {
            return;
        }
        let new_cum_tsn = rd_be32(&body[0..]);
        if !self.has_peer_tsn {
            self.peer_cum_tsn = new_cum_tsn;
            self.has_peer_tsn = true;
            self.send_sack(cb);
            return;
        }

        if tsn_gt(new_cum_tsn, self.peer_cum_tsn) {
            if self.rx_msg_in_progress {
                self.rx_msg_in_progress = false;
                self.rx_msg_len = 0;
            }
            let gap = new_cum_tsn.wrapping_sub(self.peer_cum_tsn);
            let limit = if gap < SCTP_RX_OOO_SLOTS {
                gap
            } else {
                SCTP_RX_OOO_SLOTS - 1
            };
            let mut tmp = [0u8; RX_OOO_DATA_CAP];
            for k in 1..=limit {
                let t = self.peer_cum_tsn.wrapping_add(k);
                let slot = &mut self.rx_ooo[(t & SCTP_RX_OOO_MASK) as usize];
                if slot.valid && slot.tsn == t {
                    let was_delivered = slot.delivered;
                    slot.valid = false;
                    slot.delivered = false;
                    if !was_delivered {
                        let (sid, sseq, sppid, sflags) =
                            (slot.stream_id, slot.stream_seq, slot.ppid, slot.flags);
                        let slen = slot.len as usize;
                        tmp[..slen].copy_from_slice(&slot.data[..slen]);
                        self.deliver_ordered_chunk(
                            sid,
                            sseq,
                            sppid,
                            sflags,
                            &tmp[..slen],
                            now_ms,
                            cb,
                        );
                    }
                } else {
                    self.rx_msg_in_progress = false;
                    self.rx_msg_len = 0;
                }
            }
            if gap >= SCTP_RX_OOO_SLOTS {
                self.rx_msg_in_progress = false;
                self.rx_msg_len = 0;
            }
            self.peer_cum_tsn = new_cum_tsn;

            // Advance per-stream in_ssn for skipped ordered streams (RFC 3758 3.6).
            let mut off = 4usize;
            while off + 4 <= body.len() {
                let sid = rd_be16(&body[off..]);
                let sseq = rd_be16(&body[off + 2..]);
                self.advance_in_ssn(sid, sseq);
                off += 4;
            }

            self.drain_rx_ooo(now_ms, cb);
        }

        self.send_sack(cb);
    }

    pub(crate) fn handle_sack(&mut self, body: &[u8], now_ms: u64, cb: &mut dyn SctpCallbacks) {
        if self.state != SctpState::Established || body.len() < 12 {
            return;
        }
        let cum_tsn = rd_be32(&body[0..]);
        let a_rwnd = rd_be32(&body[4..]);
        let num_gaps = rd_be16(&body[8..]);
        if 12 + num_gaps as usize * 4 > body.len() {
            return;
        }

        // Ignore stale SACKs whose cumulative TSN is behind the already-acked tail.
        if self.tx_tail != self.tx_next_send {
            let last_cum_acked = self.tx_chunks[(self.tx_tail & SCTP_TX_MASK) as usize]
                .tsn
                .wrapping_sub(1);
            if tsn_lt(cum_tsn, last_cum_acked) {
                return;
            }
        }

        self.peer_a_rwnd = a_rwnd;

        // Advance the cumulative ack tail.
        let mut newly_acked_bytes: u32 = 0;
        let mut cum_advanced = false;
        while self.tx_tail != self.tx_next_send {
            let c = &self.tx_chunks[(self.tx_tail & SCTP_TX_MASK) as usize];
            if !tsn_le(c.tsn, cum_tsn) {
                break;
            }
            if c.sent && c.sacked == 0 {
                let clen = c.len as u32;
                if self.flight_bytes >= clen {
                    self.flight_bytes -= clen;
                } else {
                    self.flight_bytes = 0;
                }
                newly_acked_bytes = newly_acked_bytes.wrapping_add(clen);
            }
            self.tx_tail = self.tx_tail.wrapping_add(1);
            cum_advanced = true;
        }

        // RFC 9260 6.2: mark previously gap-acked slots as pending re-confirmation (2) so a
        // TSN withdrawn (reneged) by the peer is cleared back to sacked = 0.
        let mut idx = self.tx_tail;
        while idx != self.tx_next_send {
            let c = &mut self.tx_chunks[(idx & SCTP_TX_MASK) as usize];
            if c.sacked == 1 {
                c.sacked = 2;
            }
            idx = idx.wrapping_add(1);
        }

        // Apply the new gap ack blocks.
        let mut highest_gap_tsn = cum_tsn;
        for g in 0..num_gaps as usize {
            let gstart = rd_be16(&body[12 + g * 4..]);
            let gend = rd_be16(&body[14 + g * 4..]);
            if gstart == 0 || gend < gstart {
                continue;
            }
            let lo = cum_tsn.wrapping_add(gstart as u32);
            let hi = cum_tsn.wrapping_add(gend as u32);
            if tsn_lt(highest_gap_tsn, hi) {
                highest_gap_tsn = hi;
            }
            let mut idx = self.tx_tail;
            while idx != self.tx_next_send {
                let c = &mut self.tx_chunks[(idx & SCTP_TX_MASK) as usize];
                if tsn_le(lo, c.tsn) && tsn_le(c.tsn, hi) {
                    if c.sacked == 0 {
                        let clen = c.len as u32;
                        if self.flight_bytes >= clen {
                            self.flight_bytes -= clen;
                        } else {
                            self.flight_bytes = 0;
                        }
                        newly_acked_bytes = newly_acked_bytes.wrapping_add(clen);
                    }
                    c.sacked = 1;
                }
                idx = idx.wrapping_add(1);
            }
        }

        // Slots still at sacked == 2 were reneged: clear and restore flight_bytes.
        let mut reneged = false;
        let mut idx = self.tx_tail;
        while idx != self.tx_next_send {
            let c = &mut self.tx_chunks[(idx & SCTP_TX_MASK) as usize];
            if c.sacked == 2 {
                c.sacked = 0;
                self.flight_bytes = self.flight_bytes.wrapping_add(c.len as u32);
                reneged = true;
            }
            idx = idx.wrapping_add(1);
        }
        if reneged && !self.t3_active && self.tx_tail != self.tx_next_send {
            self.t3_active = true;
            self.t3_expire_ms = now_ms.wrapping_add(self.rto_ms);
        }

        if num_gaps > 0 {
            let mut fast_rtx_budget = 8;
            let mut idx = self.tx_tail;
            while idx != self.tx_next_send && fast_rtx_budget > 0 {
                let i = (idx & SCTP_TX_MASK) as usize;
                if self.tx_chunks[i].sacked == 0 && tsn_lt(self.tx_chunks[i].tsn, highest_gap_tsn) {
                    let c = &mut self.tx_chunks[i];
                    c.miss_indications = c.miss_indications.wrapping_add(1);
                    if c.miss_indications == 3 {
                        let _ = self.send_data_chunk(cb, &self.tx_chunks[i]);
                        self.tx_chunks[i].send_ms = now_ms;
                        fast_rtx_budget -= 1;
                    }
                }
                idx = idx.wrapping_add(1);
            }
        }

        // Grow cwnd on acked bytes.
        if newly_acked_bytes > 0 {
            if self.cwnd < self.ssthresh {
                self.cwnd = self.cwnd.wrapping_add(newly_acked_bytes);
            } else {
                self.cwnd = self.cwnd.wrapping_add(MAX_PAYLOAD_U32);
            }
            if self.cwnd > SCTP_DEFAULT_RWND {
                self.cwnd = SCTP_DEFAULT_RWND;
            }
        }

        if self.tx_tail == self.tx_next_send {
            self.t3_active = false;
            self.rto_ms = 200;
        } else if cum_advanced {
            self.rto_ms = 200;
            self.t3_active = true;
            self.t3_expire_ms = now_ms.wrapping_add(self.rto_ms);
        }

        self.drain_user_queue(now_ms, cb);
        self.flush_tx(now_ms, cb);
    }
}
