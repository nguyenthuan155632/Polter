//! Producer side of the media path: Opus packets into the audio ring and video frames
//! packetized straight into the TX slab.

use std::sync::atomic::Ordering;

use polter_rtp::{
    h264_packetize_frame, h265_packetize_frame, PacketSink, RtpError, SlabWriter, SLAB_SLOT_SIZE,
};
use polter_sdp::VideoCodec;

use crate::internal::{lock, Inner, AUDIO_RING_MASK, AUDIO_RING_SLOTS, AUDIO_SLOT_MAX};
use crate::platform::now_ms;
use crate::{RtcError, Session, VideoFrame};

/// Packet sink writing into the TX slab (capacity `SLAB_SLOT_SIZE - 32`, leaving room for
/// the SRTP tag) and waking the I/O thread on the first and every 32nd packet.
struct SlabEmit<'a> {
    inner: &'a Inner,
    cur: Option<SlabWriter<'a>>,
    hdr_len: u8,
    twcc_offset: u8,
    enqueue_ms: u64,
    pkts_added: u64,
    emit_failed: bool,
}

impl PacketSink for SlabEmit<'_> {
    fn acquire_buf(&mut self) -> Option<&mut [u8]> {
        self.cur = None;
        match self.inner.tx_slab.acquire_write() {
            Some(w) => {
                let w = self.cur.insert(w);
                Some(&mut w.data_mut()[..SLAB_SLOT_SIZE - 32])
            }
            None => {
                self.emit_failed = true;
                None
            }
        }
    }

    fn commit_buf(&mut self, pkt_len: usize) -> Result<(), RtpError> {
        if pkt_len == 0 || pkt_len > SLAB_SLOT_SIZE - 32 {
            self.emit_failed = true;
            return Err(RtpError::CommitFailed);
        }
        let Some(w) = self.cur.take() else {
            self.emit_failed = true;
            return Err(RtpError::CommitFailed);
        };
        self.inner.tx_slab.commit_write_ex(
            w,
            pkt_len as u16,
            self.hdr_len,
            self.twcc_offset,
            self.enqueue_ms,
        );
        self.pkts_added += 1;
        if self.pkts_added == 1 || (self.pkts_added & 31) == 0 {
            self.inner.wake_io_thread();
        }
        Ok(())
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
        if !inner.connected.load(Ordering::Acquire) || !inner.audio_enabled.load(Ordering::Acquire)
        {
            return Ok(());
        }

        {
            let _audio = lock(&inner.audio_lock);
            let head = inner.audio_head.load(Ordering::Relaxed);
            let tail = inner.audio_tail.load(Ordering::Acquire);
            if head.wrapping_sub(tail) >= AUDIO_RING_SLOTS {
                return Err(RtcError::AudioRingFull);
            }
            {
                let mut slot = lock(&inner.audio_ring[(head & AUDIO_RING_MASK) as usize]);
                slot.data[..len].copy_from_slice(opus_data);
                slot.len = len as u16;
                slot.rtp_ts = rtp_ts_48khz;
            }
            inner
                .audio_head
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
        if !inner.connected.load(Ordering::Acquire) || !inner.video_enabled.load(Ordering::Acquire)
        {
            return Ok(0);
        }
        if inner.load_srtp().is_none() {
            return Ok(0);
        }

        let mut ctx = SlabEmit {
            inner,
            cur: None,
            hdr_len: 0,
            twcc_offset: 0,
            enqueue_ms: now_ms(),
            pkts_added: 0,
            emit_failed: false,
        };

        let pkts = {
            let mut sender = lock(&inner.send_lock);
            ctx.hdr_len = sender.header_len() as u8;
            ctx.twcc_offset = sender.twcc_offset();

            let pkts = if frame.codec == VideoCodec::H265 {
                h265_packetize_frame(
                    &mut sender,
                    frame.data,
                    frame.is_avcc,
                    frame.rtp_timestamp_90khz,
                    frame.is_keyframe,
                    frame.vps,
                    frame.sps,
                    frame.pps,
                    &mut ctx,
                )
            } else {
                h264_packetize_frame(
                    &mut sender,
                    frame.data,
                    frame.is_avcc,
                    frame.rtp_timestamp_90khz,
                    frame.is_keyframe,
                    frame.sps,
                    frame.pps,
                    &mut ctx,
                )
            };
            ctx.cur = None;
            if matches!(pkts, Ok(n) if n > 0) {
                sender.last_rtp_mono_ms = ctx.enqueue_ms;
            }
            pkts
        };

        if ctx.pkts_added > 0 {
            if matches!(pkts, Ok(n) if n > 0) {
                let mut st = lock(&inner.stats_lock);
                st.frames_sent += 1;
                if frame.is_keyframe {
                    st.keyframes_sent += 1;
                }
            }
            inner.wake_io_thread();
        }

        match pkts {
            Ok(n) => Ok(n),
            Err(_) => {
                if ctx.emit_failed {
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
        frame_data: &[u8],
        is_avcc: bool,
        rtp_timestamp_90khz: u32,
        is_keyframe: bool,
        sps: &[u8],
        pps: &[u8],
    ) -> Result<usize, RtcError> {
        let f = VideoFrame {
            codec: VideoCodec::H264,
            data: frame_data,
            is_avcc,
            rtp_timestamp_90khz,
            is_keyframe,
            vps: &[],
            sps,
            pps,
        };
        self.send_video_frame_ex(&f)
    }
}
