//! Producer side of the media path: Opus packets into the audio ring and video frames
//! packetized straight into the TX slab.

use std::sync::atomic::Ordering;

use polter_rtp::{
    packetize_h264, packetize_h265, PacketSink, RtpError, SlabWriter, SLAB_SLOT_SIZE,
};
use polter_sdp::CodecChoice;

use crate::fec::Protection;
use crate::internal::{
    lock, Inner, AUDIO_RING_MASK, AUDIO_RING_SLOTS, AUDIO_SLOT_MAX, FEC_PLAN_LEN,
};
use crate::platform::now_millis;
use crate::{RtcError, Session, VideoFrame};

/// Packet sink writing into the TX slab (capacity `SLAB_SLOT_SIZE - 32`, leaving room for
/// the SRTP tag) and waking the I/O thread on the first and every 32nd packet.
struct OutboxSink<'a> {
    inner: &'a Inner,
    cur: Option<SlabWriter<'a>>,
    preamble_len: u8,
    transport_cc_at: u8,
    queued_millis: u64,
    queued: u64,
    overflowed: bool,
}

impl PacketSink for OutboxSink<'_> {
    fn reserve(&mut self) -> Option<&mut [u8]> {
        self.cur = None;
        match self.inner.outbox.acquire_write() {
            Some(w) => {
                let w = self.cur.insert(w);
                Some(&mut w.data_mut()[..SLAB_SLOT_SIZE - 32])
            }
            None => {
                self.overflowed = true;
                None
            }
        }
    }

    fn submit(&mut self, wire_len: usize) -> Result<(), RtpError> {
        if wire_len == 0 || wire_len > SLAB_SLOT_SIZE - 32 {
            self.overflowed = true;
            return Err(RtpError::CommitFailed);
        }
        let Some(w) = self.cur.take() else {
            self.overflowed = true;
            return Err(RtpError::CommitFailed);
        };
        self.inner.outbox.commit_write_ex(
            w,
            wire_len as u16,
            self.preamble_len,
            self.transport_cc_at,
            self.queued_millis,
        );
        self.queued += 1;
        if self.queued == 1 || (self.queued & 31) == 0 {
            self.inner.wake_io_thread();
        }
        Ok(())
    }
}

/// After a RED-wrapped frame went into the slab, adds it to the FEC plan and queues one
/// reserved slot per FEC packet of every window that closed. A reserved slot holds the RED
/// header of the FEC packet (its sequence number taken now, right behind the media it
/// protects) and the plan; the I/O thread fills in the ULPFEC payload from the packets as
/// they went out.
fn plan_fec(
    inner: &Inner,
    sender: &mut polter_rtp::OutboundStream,
    ctx: &mut OutboxSink<'_>,
    pkts: &Result<usize, RtpError>,
    first_seq: u16,
    frame: &VideoFrame<'_>,
) {
    let mut fec = lock(&inner.fec_out);
    let fec = &mut *fec;
    if fec.ulpfec_pt == 0 {
        return;
    }
    let protection = Protection::unpack(inner.fec_rates.load(Ordering::Acquire));
    let media = match pkts {
        Ok(_) => ctx.queued as usize,
        Err(_) => {
            // Part of the frame is missing; the viewer asks for a key frame anyway.
            fec.planner.reset();
            return;
        }
    };
    fec.windows.clear();
    fec.planner.add_frame(
        first_seq,
        media,
        frame.is_intra,
        protection,
        &mut fec.windows,
    );
    for w in &fec.windows {
        for index in 0..w.fec_count {
            let Some(buf) = ctx.reserve() else {
                fec.planner.reset();
                return;
            };
            let Ok(at) = sender.write_red_block_header(buf, frame.rtp_ticks, fec.ulpfec_pt) else {
                fec.planner.reset();
                return;
            };
            if buf.len() < at + FEC_PLAN_LEN {
                fec.planner.reset();
                return;
            }
            buf[at..at + 2].copy_from_slice(&w.seq_base.to_be_bytes());
            buf[at + 2] = w.media_count as u8;
            buf[at + 3] = index as u8;
            buf[at + 4] = w.fec_count as u8;
            if ctx.submit(at + FEC_PLAN_LEN).is_err() {
                fec.planner.reset();
                return;
            }
            sender.packet_count = sender.packet_count.wrapping_add(1);
        }
    }
}

impl Session {
    /// Queues an encoded Opus packet (1..=480 bytes) in the priority audio ring for immediate
    /// SRTP transmission by the I/O thread. Thread-safe. Silently dropped (`Ok`) while not
    /// connected or with audio not negotiated; `AudioRingFull` when 64 packets are queued.
    pub fn send_audio_packet(&self, opus_data: &[u8], rtp_ts_48khz: u32) -> Result<(), RtcError> {
        let inner = &self.inner;
        let len = opus_data.len();
        if len == 0 || len > AUDIO_SLOT_MAX - 32 {
            return Err(RtcError::InvalidArgument);
        }
        if !inner.connected.load(Ordering::Acquire) || !inner.sends_audio.load(Ordering::Acquire) {
            return Ok(());
        }

        {
            let _audio = lock(&inner.opus_writer);
            let head = inner.opus_head.load(Ordering::Relaxed);
            let tail = inner.opus_tail.load(Ordering::Acquire);
            if head.wrapping_sub(tail) >= AUDIO_RING_SLOTS {
                return Err(RtcError::AudioRingFull);
            }
            {
                let mut slot = lock(&inner.opus_ring[(head & AUDIO_RING_MASK) as usize]);
                slot.data[..len].copy_from_slice(opus_data);
                slot.len = len as u16;
                slot.rtp_ticks = rtp_ts_48khz;
            }
            inner
                .opus_head
                .store(head.wrapping_add(1), Ordering::Release);
        }

        inner.wake_io_thread();
        Ok(())
    }

    /// Packetizes an H.264 or H.265 frame into the TX slab. Returns the number of RTP packets
    /// queued; 0 while not connected or with video not negotiated.
    pub fn send_video_frame_ex(&self, frame: &VideoFrame<'_>) -> Result<usize, RtcError> {
        let inner: &Inner = &self.inner;
        if frame.data.is_empty() {
            return Err(RtcError::InvalidArgument);
        }
        if !inner.connected.load(Ordering::Acquire) || !inner.sends_video.load(Ordering::Acquire) {
            return Ok(0);
        }
        if inner.load_srtp().is_none() {
            return Ok(0);
        }

        let mut ctx = OutboxSink {
            inner,
            cur: None,
            preamble_len: 0,
            transport_cc_at: 0,
            queued_millis: now_millis(),
            queued: 0,
            overflowed: false,
        };

        let pkts = {
            let mut sender = lock(&inner.video_out);
            ctx.preamble_len = sender.header_len() as u8;
            ctx.transport_cc_at = sender.transport_cc_at();

            let pkts = if frame.codec == CodecChoice::H265 {
                packetize_h265(
                    &mut sender,
                    frame.data,
                    frame.length_prefixed,
                    frame.rtp_ticks,
                    frame.is_intra,
                    frame.vps,
                    frame.sps,
                    frame.pps,
                    &mut ctx,
                )
            } else {
                packetize_h264(
                    &mut sender,
                    frame.data,
                    frame.length_prefixed,
                    frame.rtp_ticks,
                    frame.is_intra,
                    frame.sps,
                    frame.pps,
                    &mut ctx,
                )
            };
            ctx.cur = None;
            if matches!(pkts, Ok(n) if n > 0) {
                sender.last_ticks_millis = ctx.queued_millis;
            }
            if sender.red_pt != 0 {
                let first_seq = sender.seq.wrapping_sub(ctx.queued as u16);
                plan_fec(inner, &mut sender, &mut ctx, &pkts, first_seq, frame);
            }
            pkts
        };

        if ctx.queued > 0 {
            if matches!(pkts, Ok(n) if n > 0) {
                let mut st = lock(&inner.counters);
                st.frames_packed += 1;
                if frame.is_intra {
                    st.intra_packed += 1;
                }
            }
            inner.wake_io_thread();
        }

        match pkts {
            Ok(n) => Ok(n),
            Err(_) => {
                if ctx.overflowed {
                    inner.fire_request_keyframe();
                }
                Err(RtcError::Packetize)
            }
        }
    }

    /// H.264 convenience wrapper around `send_video_frame_ex`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_video_frame(
        &self,
        data: &[u8],
        length_prefixed: bool,
        rtp_ticks: u32,
        is_intra: bool,
        sps: &[u8],
        pps: &[u8],
    ) -> Result<usize, RtcError> {
        let f = VideoFrame {
            codec: CodecChoice::H264,
            data,
            length_prefixed,
            rtp_ticks,
            is_intra,
            vps: &[],
            sps,
            pps,
        };
        self.send_video_frame_ex(&f)
    }
}
