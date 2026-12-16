//! DATA, SACK and FORWARD-TSN handling, DCEP dispatch and the outbound queues.

use std::sync::atomic::Ordering;

use crate::assoc::{SctpState, TxChunk, REORDER_MASK, RX_OOO_DATA_CAP, SEND_QUEUE_MASK};
use crate::*;

const MAX_PAYLOAD_U32: u32 = CHUNK_PAYLOAD_LIMIT as u32;

impl Sctp {
    fn advance_in_ssn(&mut self, stream_no: u16, completed_ssn: u16) {
        let cur = &mut self.in_stream_seqno[(stream_no % STREAM_LIMIT) as usize];
        let next = completed_ssn.wrapping_add(1);
        if (next.wrapping_sub(*cur) as i16) > 0 {
            *cur = next;
        }
    }

    pub(crate) fn send_sack(&mut self, cb: &mut dyn SctpCallbacks) {
        if !self.has_far_tsn || self.state != SctpState::Established {
            return;
        }
        let mut block_starts = [0u16; 32];
        let mut block_ends = [0u16; 32];
        let mut gap_blocks: u16 = 0;

        let mut gap_acked = false;
        for d in 1..REORDER_SLOTS {
            let tsn = self.far_cumulative_tsn.wrapping_add(d);
            let slot = &self.reorder[(tsn & REORDER_MASK) as usize];
            let present = slot.valid && slot.tsn == tsn;
            if present && !gap_acked {
                if gap_blocks < 32 {
                    block_starts[gap_blocks as usize] = d as u16;
                    block_ends[gap_blocks as usize] = d as u16;
                    gap_acked = true;
                }
            } else if present && gap_acked {
                block_ends[gap_blocks as usize] = d as u16;
            } else if !present && gap_acked {
                gap_blocks += 1;
                gap_acked = false;
            }
        }
        if gap_acked {
            gap_blocks += 1;
        }

        let duplicate_total = self.duplicates_len as u16;
        let clen = 16 + gap_blocks as usize * 4 + duplicate_total as usize * 4;
        let mut chunk = [0u8; 16 + 32 * 4 + 8 * 4];
        chunk[0] = chunk::SACK;
        chunk[1] = 0;
        put_be16(&mut chunk[2..], clen as u16);
        put_be32(&mut chunk[4..], self.far_cumulative_tsn);
        let rwnd = if self.inbound_msg_len < (DEFAULT_RECEIVE_WINDOW - 65536) as usize {
            DEFAULT_RECEIVE_WINDOW - self.inbound_msg_len as u32
        } else {
            65536
        };
        put_be32(&mut chunk[8..], rwnd);
        put_be16(&mut chunk[12..], gap_blocks);
        put_be16(&mut chunk[14..], duplicate_total);

        let mut off = 16usize;
        for i in 0..gap_blocks as usize {
            put_be16(&mut chunk[off..], block_starts[i]);
            put_be16(&mut chunk[off + 2..], block_ends[i]);
            off += 4;
        }
        for i in 0..duplicate_total as usize {
            put_be32(&mut chunk[off..], self.duplicates[i]);
            off += 4;
        }

        self.duplicates_len = 0;
        self.inbound_unacked_packets = 0;
        self.sack_due = false;
        let _ = self.send_raw_packet(cb, self.far_tag, &chunk[..clen]);
    }

    pub(crate) fn send_data_chunk(&self, cb: &mut dyn SctpCallbacks, c: &TxChunk) -> i32 {
        let mut chunk = [0u8; 16 + CHUNK_PAYLOAD_LIMIT + 4];
        let clen = 16 + c.len as usize;
        let padded = (clen + 3) & !3;

        chunk[0] = chunk::DATA;
        chunk[1] = c.flags;
        put_be16(&mut chunk[2..], clen as u16);
        put_be32(&mut chunk[4..], c.tsn);
        put_be16(&mut chunk[8..], c.stream_no);
        put_be16(&mut chunk[10..], c.stream_seqno);
        put_be32(&mut chunk[12..], c.ppid);
        chunk[16..clen].copy_from_slice(&c.data[..c.len as usize]);
        self.send_raw_packet(cb, self.far_tag, &chunk[..padded])
    }

    pub(crate) fn flush_tx(&mut self, now_millis: u64, cb: &mut dyn SctpCallbacks) {
        if self.state != SctpState::Established {
            return;
        }

        let mut limit = self.cwnd;
        if self.far_advertised_window < limit {
            limit = self.far_advertised_window;
        }

        while self.outbound_next_send != self.outbound_head {
            let i = (self.outbound_next_send & SEND_QUEUE_MASK) as usize;
            let clen = self.outbound_chunks[i].len as u32;
            if self.far_advertised_window == 0 {
                // RFC 9260 6.1: zero-window probe, at most one packet in flight.
                if self.bytes_in_flight > 0 {
                    break;
                }
            } else if self.bytes_in_flight > 0 && self.bytes_in_flight.wrapping_add(clen) > limit {
                break;
            }
            let rc = self.send_data_chunk(cb, &self.outbound_chunks[i]);
            if rc <= 0 {
                break;
            }
            let c = &mut self.outbound_chunks[i];
            c.sent = true;
            c.send_millis = now_millis;
            self.bytes_in_flight = self.bytes_in_flight.wrapping_add(clen);
            self.outbound_next_send = self.outbound_next_send.wrapping_add(1);
            if !self.t3_armed {
                self.t3_armed = true;
                self.t3_expire_millis = now_millis.wrapping_add(self.rto_millis);
            }
            if self.far_advertised_window == 0 {
                break; // sent the single zero-window probe
            }
        }
    }

    pub(crate) fn enqueue_chunks(
        &mut self,
        stream_no: u16,
        mut ppid: u32,
        data: &[u8],
        now_millis: u64,
        cb: &mut dyn SctpCallbacks,
    ) -> Result<(), SctpError> {
        if data.len() > SCTP_MAX_MSG_SIZE {
            return Err(SctpError::MessageTooLarge);
        }
        let filler = [0u8; 1];
        let mut data = data;
        if data.is_empty() {
            // RFC 8831 6.6: an empty message is one zero byte with PPID 56/57.
            data = &filler;
            if ppid == ppid::STRING {
                ppid = ppid::STRING_EMPTY;
            } else if ppid == ppid::BINARY {
                ppid = ppid::BINARY_EMPTY;
            }
        }
        let len = data.len();

        let chunk_total = len.div_ceil(CHUNK_PAYLOAD_LIMIT) as u32;
        let used = self.outbound_head.wrapping_sub(self.outbound_tail);
        if used + chunk_total > SEND_QUEUE_SLOTS {
            return Err(SctpError::RingFull);
        }

        let ssn_slot = &mut self.out_stream_seqno[(stream_no % STREAM_LIMIT) as usize];
        let ssn = *ssn_slot;
        *ssn_slot = ssn.wrapping_add(1);
        let mut off = 0usize;
        for i in 0..chunk_total {
            let rem = len - off;
            let clen = rem.min(CHUNK_PAYLOAD_LIMIT);
            let tsn = self.upcoming_tsn;
            self.upcoming_tsn = self.upcoming_tsn.wrapping_add(1);
            let c = &mut self.outbound_chunks[(self.outbound_head & SEND_QUEUE_MASK) as usize];
            c.tsn = tsn;
            c.ppid = ppid;
            c.stream_no = stream_no;
            c.stream_seqno = ssn;
            c.len = clen as u16;
            c.flags = 0;
            if i == 0 {
                c.flags |= flag::BEGIN;
            }
            if i + 1 == chunk_total {
                c.flags |= flag::END;
            }
            c.sent = false;
            c.sacked = 0;
            c.miss_reports = 0;
            c.send_millis = 0;
            c.data[..clen].copy_from_slice(&data[off..off + clen]);
            self.outbound_head = self.outbound_head.wrapping_add(1);
            off += clen;
        }

        self.flush_tx(now_millis, cb);
        Ok(())
    }

    pub(crate) fn drain_user_queue(&mut self, now_millis: u64, cb: &mut dyn SctpCallbacks) {
        if self.state != SctpState::Established {
            return;
        }

        loop {
            {
                let mut q = self.shared.lock_queue();
                if q.msg_tail == q.msg_head {
                    break;
                }
                let desc = q.msgs[(q.msg_tail % PENDING_MESSAGE_LIMIT) as usize];

                let usable_len = if desc.len == 0 { 1 } else { desc.len };
                let chunk_total = usable_len.div_ceil(MAX_PAYLOAD_U32);
                let used = self.outbound_head.wrapping_sub(self.outbound_tail);
                if used + chunk_total > SEND_QUEUE_SLOTS {
                    break;
                }

                // Copy straight from the circular buffer into the chunk ring under the lock.
                let ssn_slot = &mut self.out_stream_seqno[(desc.stream_no % STREAM_LIMIT) as usize];
                let ssn = *ssn_slot;
                *ssn_slot = ssn.wrapping_add(1);
                let ppid = desc.ppid;
                if desc.len == 0 {
                    let tsn = self.upcoming_tsn;
                    self.upcoming_tsn = self.upcoming_tsn.wrapping_add(1);
                    let c =
                        &mut self.outbound_chunks[(self.outbound_head & SEND_QUEUE_MASK) as usize];
                    c.tsn = tsn;
                    c.ppid = if ppid == ppid::STRING {
                        ppid::STRING_EMPTY
                    } else {
                        ppid
                    };
                    c.stream_no = desc.stream_no;
                    c.stream_seqno = ssn;
                    c.len = 1;
                    c.flags = flag::BEGIN | flag::END;
                    c.sent = false;
                    c.sacked = 0;
                    c.miss_reports = 0;
                    c.send_millis = 0;
                    c.data[0] = 0;
                    self.outbound_head = self.outbound_head.wrapping_add(1);
                } else {
                    let mut off = 0u32;
                    for i in 0..chunk_total {
                        let rem = desc.len - off;
                        let clen = rem.min(MAX_PAYLOAD_U32);
                        let tsn = self.upcoming_tsn;
                        self.upcoming_tsn = self.upcoming_tsn.wrapping_add(1);
                        let c = &mut self.outbound_chunks
                            [(self.outbound_head & SEND_QUEUE_MASK) as usize];
                        c.tsn = tsn;
                        c.ppid = ppid;
                        c.stream_no = desc.stream_no;
                        c.stream_seqno = ssn;
                        c.len = clen as u16;
                        c.flags = 0;
                        if i == 0 {
                            c.flags |= flag::BEGIN;
                        }
                        if i + 1 == chunk_total {
                            c.flags |= flag::END;
                        }
                        c.sent = false;
                        c.sacked = 0;
                        c.miss_reports = 0;
                        c.send_millis = 0;

                        let bpos = (desc.bytes_at.wrapping_add(off) % PENDING_BYTES_LIMIT) as usize;
                        let first = PENDING_BYTES_LIMIT as usize - bpos;
                        let clen = clen as usize;
                        if first >= clen {
                            c.data[..clen].copy_from_slice(&q.buf[bpos..bpos + clen]);
                        } else {
                            c.data[..first].copy_from_slice(&q.buf[bpos..bpos + first]);
                            c.data[first..clen].copy_from_slice(&q.buf[..clen - first]);
                        }
                        self.outbound_head = self.outbound_head.wrapping_add(1);
                        off += clen as u32;
                    }
                }

                q.buf_tail = q.buf_tail.wrapping_add(desc.len);
                q.msg_tail = q.msg_tail.wrapping_add(1);
            }

            self.flush_tx(now_millis, cb);
        }
    }

    fn dispatch_message(
        &mut self,
        stream_no: u16,
        ppid: u32,
        data: &[u8],
        now_millis: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        let len = data.len();
        if ppid == ppid::DCEP {
            if len >= 12 && data[0] == dcep::OPEN {
                let label_size = be16(&data[8..]) as usize;
                let protocol_len = be16(&data[10..]) as usize;
                if 12 + label_size + protocol_len <= len {
                    let copied = label_size.min(127);
                    let raw = &data[12..12 + copied];
                    let label = match raw.iter().position(|&b| b == 0) {
                        Some(n) => &raw[..n],
                        None => raw,
                    };

                    if label != b"mouse" {
                        if !self.shared.channel_ready.load(Ordering::Acquire) || label == b"input" {
                            self.shared.dc_stream_id.store(stream_no, Ordering::Release);
                        }
                        self.shared.channel_ready.store(true, Ordering::Release);
                    }

                    let ack = [dcep::ACK];
                    let _ = self.enqueue_chunks(stream_no, ppid::DCEP, &ack, now_millis, cb);

                    cb.on_channel_open(stream_no, label);
                }
            } else if len >= 1 && data[0] == dcep::ACK {
                if !self.shared.channel_ready.load(Ordering::Acquire) {
                    self.shared.dc_stream_id.store(stream_no, Ordering::Release);
                }
                self.shared.channel_ready.store(true, Ordering::Release);
            }
            return;
        }

        if ppid == ppid::STRING || ppid == ppid::BINARY {
            cb.on_channel_message(stream_no, ppid, data);
        } else if ppid == ppid::STRING_EMPTY || ppid == ppid::BINARY_EMPTY {
            cb.on_channel_message(stream_no, ppid, &[]);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn deliver_ordered_chunk(
        &mut self,
        stream_no: u16,
        stream_seqno: u16,
        ppid: u32,
        flags: u8,
        payload: &[u8],
        now_millis: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        let is_unordered = flags & flag::UNORDERED != 0;
        let begins = flags & flag::BEGIN != 0;
        let ends = flags & flag::END != 0;

        if begins && ends {
            // Fast path: unfragmented single-chunk message.
            if !is_unordered {
                self.advance_in_ssn(stream_no, stream_seqno);
            }
            self.dispatch_message(stream_no, ppid, payload, now_millis, cb);
            return;
        }

        if begins {
            self.inbound_msg_in_progress = true;
            self.inbound_msg_stream_id = stream_no;
            self.inbound_msg_stream_seqno = stream_seqno;
            self.inbound_msg_ppid = ppid;
            self.inbound_msg_len = 0;
        } else if !self.inbound_msg_in_progress
            || stream_no != self.inbound_msg_stream_id
            || (!is_unordered && stream_seqno != self.inbound_msg_stream_seqno)
        {
            self.inbound_msg_in_progress = false;
            self.inbound_msg_len = 0;
            return;
        }
        if self.inbound_msg_len + payload.len() > SCTP_MAX_MSG_SIZE {
            self.inbound_msg_in_progress = false;
            self.inbound_msg_len = 0;
            return;
        }
        if !payload.is_empty() {
            let at = self.inbound_msg_len;
            self.inbound_msg_buffer[at..at + payload.len()].copy_from_slice(payload);
            self.inbound_msg_len += payload.len();
        }

        if ends {
            let total = self.inbound_msg_len;
            let sid = self.inbound_msg_stream_id;
            let sseq = self.inbound_msg_stream_seqno;
            let mppid = self.inbound_msg_ppid;
            self.inbound_msg_in_progress = false;
            self.inbound_msg_len = 0;
            if !is_unordered {
                self.advance_in_ssn(sid, sseq);
            }
            let buf = std::mem::take(&mut self.inbound_msg_buffer);
            self.dispatch_message(sid, mppid, &buf[..total], now_millis, cb);
            self.inbound_msg_buffer = buf;
        }
    }

    fn release_stream_ooo(&mut self, stream_no: u16, now_millis: u64, cb: &mut dyn SctpCallbacks) {
        if stream_no >= STREAM_LIMIT || self.inbound_msg_in_progress {
            return;
        }
        let mut tmp = [0u8; RX_OOO_DATA_CAP];
        loop {
            let mut progressed = false;
            for k in 1..REORDER_SLOTS {
                let t = self.far_cumulative_tsn.wrapping_add(k);
                let si = (t & REORDER_MASK) as usize;
                let s = &self.reorder[si];
                if !s.valid || s.delivered || s.tsn != t {
                    continue;
                }
                if s.stream_no != stream_no
                    || s.flags & flag::UNORDERED != 0
                    || s.flags & flag::BEGIN == 0
                    || s.flags & flag::END == 0
                {
                    continue;
                }
                if s.stream_seqno == self.in_stream_seqno[stream_no as usize] {
                    let ppid = s.ppid;
                    let len = s.len as usize;
                    tmp[..len].copy_from_slice(&s.data[..len]);
                    self.in_stream_seqno[stream_no as usize] =
                        self.in_stream_seqno[stream_no as usize].wrapping_add(1);
                    let s = &mut self.reorder[si];
                    s.delivered = true;
                    s.len = 0;
                    self.dispatch_message(stream_no, ppid, &tmp[..len], now_millis, cb);
                    progressed = true;
                    if self.inbound_msg_in_progress {
                        return;
                    }
                }
            }
            if !progressed {
                break;
            }
        }
    }

    fn drain_rx_ooo(&mut self, now_millis: u64, cb: &mut dyn SctpCallbacks) {
        let mut sequenced_streams: u64 = 0;
        let mut tmp = [0u8; RX_OOO_DATA_CAP];
        loop {
            let upcoming_tsn = self.far_cumulative_tsn.wrapping_add(1);
            let slot = &mut self.reorder[(upcoming_tsn & REORDER_MASK) as usize];
            if !slot.valid || slot.tsn != upcoming_tsn {
                break;
            }
            let already_delivered = slot.delivered;
            let sflags = slot.flags;
            let sid = slot.stream_no;
            let sseq = slot.stream_seqno;
            let sppid = slot.ppid;
            let slen = slot.len as usize;
            slot.valid = false;
            slot.delivered = false;
            if !already_delivered {
                tmp[..slen].copy_from_slice(&slot.data[..slen]);
            }
            self.far_cumulative_tsn = upcoming_tsn;
            if !already_delivered {
                self.deliver_ordered_chunk(sid, sseq, sppid, sflags, &tmp[..slen], now_millis, cb);
                if sflags & flag::UNORDERED == 0 && sid < STREAM_LIMIT {
                    sequenced_streams |= 1u64 << sid;
                }
            }
        }
        if sequenced_streams != 0 {
            let mut sid = 0u16;
            while sid < STREAM_LIMIT && sequenced_streams != 0 {
                if sequenced_streams & (1u64 << sid) != 0 {
                    sequenced_streams &= !(1u64 << sid);
                    self.release_stream_ooo(sid, now_millis, cb);
                }
                sid += 1;
            }
        }
    }

    pub(crate) fn handle_data(
        &mut self,
        flags: u8,
        body: &[u8],
        now_millis: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        if self.state != SctpState::Established || body.len() < 12 {
            return;
        }
        let tsn = be32(&body[0..]);
        let stream_no = be16(&body[4..]);
        let stream_seqno = be16(&body[6..]);
        let ppid = be32(&body[8..]);
        let payload = &body[12..];
        let content_len = payload.len();

        if !self.has_far_tsn {
            self.far_cumulative_tsn = tsn.wrapping_sub(1);
            self.has_far_tsn = true;
        }

        if tsn_le(tsn, self.far_cumulative_tsn) {
            // Duplicate TSN.
            if self.duplicates_len < 8 {
                self.duplicates[self.duplicates_len] = tsn;
                self.duplicates_len += 1;
            }
            self.send_sack(cb);
            return;
        }

        let diff = tsn.wrapping_sub(self.far_cumulative_tsn);
        if diff == 1 {
            self.far_cumulative_tsn = tsn;
            self.deliver_ordered_chunk(
                stream_no,
                stream_seqno,
                ppid,
                flags,
                payload,
                now_millis,
                cb,
            );
            // Drain contiguous out-of-order buffered chunks.
            self.drain_rx_ooo(now_millis, cb);
            if flags & flag::UNORDERED == 0 && stream_no < STREAM_LIMIT {
                self.release_stream_ooo(stream_no, now_millis, cb);
            }

            self.inbound_unacked_packets = self.inbound_unacked_packets.wrapping_add(1);
            if self.inbound_unacked_packets >= 2 {
                self.send_sack(cb);
            } else if !self.sack_due {
                self.sack_due = true;
                self.sack_expire_millis = now_millis.wrapping_add(20);
            }
        } else if diff < REORDER_SLOTS {
            let si = (tsn & REORDER_MASK) as usize;
            let ube = flag::UNORDERED | flag::BEGIN | flag::END;
            let be = flag::BEGIN | flag::END;
            if self.reorder[si].valid && self.reorder[si].tsn == tsn {
                if self.duplicates_len < 8 {
                    self.duplicates[self.duplicates_len] = tsn;
                    self.duplicates_len += 1;
                }
            } else if flags & ube == ube {
                // Fast path A: unordered single fragment delivered immediately.
                let slot = &mut self.reorder[si];
                slot.valid = true;
                slot.delivered = true;
                slot.tsn = tsn;
                slot.len = 0;
                self.dispatch_message(stream_no, ppid, payload, now_millis, cb);
            } else if flags & flag::UNORDERED == 0
                && flags & be == be
                && !self.inbound_msg_in_progress
                && stream_no < STREAM_LIMIT
                && stream_seqno == self.in_stream_seqno[stream_no as usize]
            {
                // Fast path B: ordered single fragment on an independent stream.
                self.in_stream_seqno[stream_no as usize] =
                    self.in_stream_seqno[stream_no as usize].wrapping_add(1);
                let slot = &mut self.reorder[si];
                slot.valid = true;
                slot.delivered = true;
                slot.tsn = tsn;
                slot.len = 0;
                self.dispatch_message(stream_no, ppid, payload, now_millis, cb);
                self.release_stream_ooo(stream_no, now_millis, cb);
            } else if content_len <= RX_OOO_DATA_CAP {
                let slot = &mut self.reorder[si];
                slot.valid = true;
                slot.delivered = false;
                slot.tsn = tsn;
                slot.stream_no = stream_no;
                slot.stream_seqno = stream_seqno;
                slot.ppid = ppid;
                slot.flags = flags;
                slot.len = content_len as u16;
                slot.data[..content_len].copy_from_slice(payload);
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
        now_millis: u64,
        cb: &mut dyn SctpCallbacks,
    ) {
        if self.state != SctpState::Established || body.len() < 4 {
            return;
        }
        let new_cumulative_tsn = be32(&body[0..]);
        if !self.has_far_tsn {
            self.far_cumulative_tsn = new_cumulative_tsn;
            self.has_far_tsn = true;
            self.send_sack(cb);
            return;
        }

        if tsn_gt(new_cumulative_tsn, self.far_cumulative_tsn) {
            if self.inbound_msg_in_progress {
                self.inbound_msg_in_progress = false;
                self.inbound_msg_len = 0;
            }
            let gap = new_cumulative_tsn.wrapping_sub(self.far_cumulative_tsn);
            let limit = if gap < REORDER_SLOTS {
                gap
            } else {
                REORDER_SLOTS - 1
            };
            let mut tmp = [0u8; RX_OOO_DATA_CAP];
            for k in 1..=limit {
                let t = self.far_cumulative_tsn.wrapping_add(k);
                let slot = &mut self.reorder[(t & REORDER_MASK) as usize];
                if slot.valid && slot.tsn == t {
                    let already_delivered = slot.delivered;
                    slot.valid = false;
                    slot.delivered = false;
                    if !already_delivered {
                        let (sid, sseq, sppid, sflags) =
                            (slot.stream_no, slot.stream_seqno, slot.ppid, slot.flags);
                        let slen = slot.len as usize;
                        tmp[..slen].copy_from_slice(&slot.data[..slen]);
                        self.deliver_ordered_chunk(
                            sid,
                            sseq,
                            sppid,
                            sflags,
                            &tmp[..slen],
                            now_millis,
                            cb,
                        );
                    }
                } else {
                    self.inbound_msg_in_progress = false;
                    self.inbound_msg_len = 0;
                }
            }
            if gap >= REORDER_SLOTS {
                self.inbound_msg_in_progress = false;
                self.inbound_msg_len = 0;
            }
            self.far_cumulative_tsn = new_cumulative_tsn;

            // Advance per-stream in_stream_seqno for skipped ordered streams (RFC 3758 3.6).
            let mut off = 4usize;
            while off + 4 <= body.len() {
                let sid = be16(&body[off..]);
                let sseq = be16(&body[off + 2..]);
                self.advance_in_ssn(sid, sseq);
                off += 4;
            }

            self.drain_rx_ooo(now_millis, cb);
        }

        self.send_sack(cb);
    }

    pub(crate) fn handle_sack(&mut self, body: &[u8], now_millis: u64, cb: &mut dyn SctpCallbacks) {
        if self.state != SctpState::Established || body.len() < 12 {
            return;
        }
        let cumulative_tsn = be32(&body[0..]);
        let advertised_window = be32(&body[4..]);
        let block_total = be16(&body[8..]);
        if 12 + block_total as usize * 4 > body.len() {
            return;
        }

        // Ignore stale SACKs whose cumulative TSN is behind the already-acked tail.
        if self.outbound_tail != self.outbound_next_send {
            let prior_cumulative_ack = self.outbound_chunks
                [(self.outbound_tail & SEND_QUEUE_MASK) as usize]
                .tsn
                .wrapping_sub(1);
            if tsn_lt(cumulative_tsn, prior_cumulative_ack) {
                return;
            }
        }

        self.far_advertised_window = advertised_window;

        // Advance the cumulative ack tail.
        let mut freed_bytes: u32 = 0;
        let mut cumulative_advanced = false;
        while self.outbound_tail != self.outbound_next_send {
            let c = &self.outbound_chunks[(self.outbound_tail & SEND_QUEUE_MASK) as usize];
            if !tsn_le(c.tsn, cumulative_tsn) {
                break;
            }
            if c.sent && c.sacked == 0 {
                let clen = c.len as u32;
                if self.bytes_in_flight >= clen {
                    self.bytes_in_flight -= clen;
                } else {
                    self.bytes_in_flight = 0;
                }
                freed_bytes = freed_bytes.wrapping_add(clen);
            }
            self.outbound_tail = self.outbound_tail.wrapping_add(1);
            cumulative_advanced = true;
        }

        // RFC 9260 6.2: mark previously gap-acked slots as pending re-confirmation (2) so a
        // TSN withdrawn (reneged) by the peer is cleared back to sacked = 0.
        let mut idx = self.outbound_tail;
        while idx != self.outbound_next_send {
            let c = &mut self.outbound_chunks[(idx & SEND_QUEUE_MASK) as usize];
            if c.sacked == 1 {
                c.sacked = 2;
            }
            idx = idx.wrapping_add(1);
        }

        // Apply the new gap ack blocks.
        let mut highest_sacked_tsn = cumulative_tsn;
        for g in 0..block_total as usize {
            let gstart = be16(&body[12 + g * 4..]);
            let gend = be16(&body[14 + g * 4..]);
            if gstart == 0 || gend < gstart {
                continue;
            }
            let lo = cumulative_tsn.wrapping_add(gstart as u32);
            let hi = cumulative_tsn.wrapping_add(gend as u32);
            if tsn_lt(highest_sacked_tsn, hi) {
                highest_sacked_tsn = hi;
            }
            let mut idx = self.outbound_tail;
            while idx != self.outbound_next_send {
                let c = &mut self.outbound_chunks[(idx & SEND_QUEUE_MASK) as usize];
                if tsn_le(lo, c.tsn) && tsn_le(c.tsn, hi) {
                    if c.sacked == 0 {
                        let clen = c.len as u32;
                        if self.bytes_in_flight >= clen {
                            self.bytes_in_flight -= clen;
                        } else {
                            self.bytes_in_flight = 0;
                        }
                        freed_bytes = freed_bytes.wrapping_add(clen);
                    }
                    c.sacked = 1;
                }
                idx = idx.wrapping_add(1);
            }
        }

        // Slots still at sacked == 2 were reneged: clear and restore bytes_in_flight.
        let mut reneged = false;
        let mut idx = self.outbound_tail;
        while idx != self.outbound_next_send {
            let c = &mut self.outbound_chunks[(idx & SEND_QUEUE_MASK) as usize];
            if c.sacked == 2 {
                c.sacked = 0;
                self.bytes_in_flight = self.bytes_in_flight.wrapping_add(c.len as u32);
                reneged = true;
            }
            idx = idx.wrapping_add(1);
        }
        if reneged && !self.t3_armed && self.outbound_tail != self.outbound_next_send {
            self.t3_armed = true;
            self.t3_expire_millis = now_millis.wrapping_add(self.rto_millis);
        }

        if block_total > 0 {
            let mut fast_repair_budget = 8;
            let mut idx = self.outbound_tail;
            while idx != self.outbound_next_send && fast_repair_budget > 0 {
                let i = (idx & SEND_QUEUE_MASK) as usize;
                if self.outbound_chunks[i].sacked == 0
                    && tsn_lt(self.outbound_chunks[i].tsn, highest_sacked_tsn)
                {
                    let c = &mut self.outbound_chunks[i];
                    c.miss_reports = c.miss_reports.wrapping_add(1);
                    if c.miss_reports == 3 {
                        let _ = self.send_data_chunk(cb, &self.outbound_chunks[i]);
                        self.outbound_chunks[i].send_millis = now_millis;
                        fast_repair_budget -= 1;
                    }
                }
                idx = idx.wrapping_add(1);
            }
        }

        // Grow cwnd on acked bytes.
        if freed_bytes > 0 {
            if self.cwnd < self.ssthresh {
                self.cwnd = self.cwnd.wrapping_add(freed_bytes);
            } else {
                self.cwnd = self.cwnd.wrapping_add(MAX_PAYLOAD_U32);
            }
            if self.cwnd > DEFAULT_RECEIVE_WINDOW {
                self.cwnd = DEFAULT_RECEIVE_WINDOW;
            }
        }

        if self.outbound_tail == self.outbound_next_send {
            self.t3_armed = false;
            self.rto_millis = 200;
        } else if cumulative_advanced {
            self.rto_millis = 200;
            self.t3_armed = true;
            self.t3_expire_millis = now_millis.wrapping_add(self.rto_millis);
        }

        self.drain_user_queue(now_millis, cb);
        self.flush_tx(now_millis, cb);
    }
}
