//! Per-session audio pipeline: Opus encoder lifetime, 48 kHz RTP timestamp keeping and hand-off
//! of each packet to the RTC engine, plus start/stop of system audio capture.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::capture::SystemAudioCapture;
use crate::encoder::{OpusEncoder, FRAME_COUNT_PER_PACKET};

/// Silence gap after which the RTP timestamp is advanced by the elapsed wall time (100 ms).
pub const GAP_RESYNC_NS: u64 = 100_000_000;

/// Receiver of encoded Opus packets, normally the RTC engine's `send_audio_packet`.
pub trait OpusPacketSink: Send {
    /// Takes one Opus packet with its 48 kHz RTP timestamp; the return code is ignored.
    fn on_opus_packet(&mut self, opus_data: &[u8], rtp_ts_48khz: u32) -> i32;
}

impl<F> OpusPacketSink for F
where
    F: FnMut(&[u8], u32) -> i32 + Send,
{
    fn on_opus_packet(&mut self, opus_data: &[u8], rtp_ts_48khz: u32) -> i32 {
        self(opus_data, rtp_ts_48khz)
    }
}

/// Converts a nanosecond duration to 48 kHz sample ticks, wrapping on overflow.
pub fn samples_48k(ns: u64) -> u32 {
    let whole_ms = ns / 1_000_000;
    let rem_ns = ns % 1_000_000;
    let samples = whole_ms
        .wrapping_mul(48)
        .wrapping_add(rem_ns.wrapping_mul(48) / 1_000_000);
    samples as u32
}

extern "C" {
    fn clock_gettime_nsec_np(clock_id: u32) -> u64;
}
const CLOCK_UPTIME_RAW: u32 = 8;

/// Monotonic uptime in nanoseconds (the clock behind `DispatchTime.now().uptimeNanoseconds`).
pub fn uptime_ns() -> u64 {
    // SAFETY: plain libc call with a valid clock id; no pointers involved.
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

struct AudioState {
    sink: Option<Box<dyn OpusPacketSink>>,
    encoder: Option<OpusEncoder>,
    rtp_timestamp: u32,
    last_host_time_ns: u64,
}

struct ControlState {
    has_audio: bool,
    capture: Option<SystemAudioCapture>,
}

/// Audio half of a media session; shared between the control path and the capture queue.
pub struct AudioPipeline {
    use_system_audio_capture: bool,
    audio: Mutex<AudioState>,
    control: Mutex<ControlState>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl AudioPipeline {
    /// Creates a pipeline; `sink` is the engine handle (packets are dropped while it is `None`).
    pub fn new(use_system_audio_capture: bool, sink: Option<Box<dyn OpusPacketSink>>) -> Arc<Self> {
        Arc::new(Self {
            use_system_audio_capture,
            audio: Mutex::new(AudioState {
                sink,
                encoder: None,
                rtp_timestamp: 0,
                last_host_time_ns: 0,
            }),
            control: Mutex::new(ControlState {
                has_audio: false,
                capture: None,
            }),
        })
    }

    /// Whether system audio capture is started when audio is enabled.
    pub fn use_system_audio_capture(&self) -> bool {
        self.use_system_audio_capture
    }

    /// Whether the negotiated session currently carries audio.
    pub fn has_audio(&self) -> bool {
        lock(&self.control).has_audio
    }

    /// Whether an Opus encoder currently exists.
    pub fn has_encoder(&self) -> bool {
        lock(&self.audio).encoder.is_some()
    }

    /// Current next RTP timestamp (48 kHz units).
    pub fn rtp_timestamp(&self) -> u32 {
        lock(&self.audio).rtp_timestamp
    }

    /// Replaces the engine handle; `None` mirrors clearing it when the session closes.
    pub fn set_sink(&self, sink: Option<Box<dyn OpusPacketSink>>) {
        lock(&self.audio).sink = sink;
    }

    /// Enables audio after (re)negotiation: creates the encoder, sets `has_audio`, and starts
    /// system audio capture when configured and not already running.
    pub fn enable_audio_pipeline(self: &Arc<Self>) {
        self.enable_encoder_at(uptime_ns());
        let mut control = lock(&self.control);
        control.has_audio = true;
        if !self.use_system_audio_capture || control.capture.is_some() {
            return;
        }
        let weak = Arc::downgrade(self);
        control.capture = Some(SystemAudioCapture::start(Box::new(move |pcm: &[i16]| {
            if let Some(pipeline) = weak.upgrade() {
                pipeline.push_audio_pcm(pcm, 0);
            }
        })));
    }

    /// Encoder part of `enable_audio_pipeline` with an explicit clock reading: when re-enabling
    /// after a pause, advances the RTP timestamp by the time elapsed since the last packet.
    pub fn enable_encoder_at(&self, now_ns: u64) {
        let mut st = lock(&self.audio);
        if st.encoder.is_none() {
            if st.last_host_time_ns != 0 && now_ns > st.last_host_time_ns {
                let elapsed = now_ns - st.last_host_time_ns;
                st.rtp_timestamp = st.rtp_timestamp.wrapping_add(samples_48k(elapsed));
                st.last_host_time_ns = now_ns;
            }
            st.encoder = OpusEncoder::new().ok();
        }
    }

    /// Stops system audio capture, drops the encoder and clears `has_audio`.
    pub fn disable_audio_pipeline(&self) {
        let capture = {
            let mut control = lock(&self.control);
            control.capture.take()
        };
        if let Some(capture) = capture {
            capture.stop();
        }
        lock(&self.audio).encoder = None;
        lock(&self.control).has_audio = false;
    }

    /// Submits 48 kHz stereo interleaved Int16 PCM; `host_time` is accepted and ignored.
    pub fn push_audio_pcm(&self, interleaved_int16: &[i16], _host_time: u64) {
        self.push_audio_pcm_at(interleaved_int16, uptime_ns());
    }

    /// `push_audio_pcm` with an explicit clock reading in nanoseconds.
    pub fn push_audio_pcm_at(&self, interleaved_int16: &[i16], now_ns: u64) {
        let mut guard = lock(&self.audio);
        let st = &mut *guard;
        let (Some(sink), Some(encoder)) = (st.sink.as_mut(), st.encoder.as_mut()) else {
            return;
        };
        if st.last_host_time_ns != 0 && now_ns > st.last_host_time_ns {
            let gap_ns = now_ns - st.last_host_time_ns;
            if gap_ns > GAP_RESYNC_NS {
                st.rtp_timestamp = st.rtp_timestamp.wrapping_add(samples_48k(gap_ns));
                st.last_host_time_ns = now_ns;
            }
        }
        let rtp_timestamp = &mut st.rtp_timestamp;
        let last_host_time_ns = &mut st.last_host_time_ns;
        encoder.push_pcm(interleaved_int16, |opus| {
            let ts = *rtp_timestamp;
            *rtp_timestamp = rtp_timestamp.wrapping_add(FRAME_COUNT_PER_PACKET as u32);
            *last_host_time_ns = now_ns;
            let _ = sink.on_opus_packet(opus, ts);
        });
    }
}
