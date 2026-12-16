//! AudioToolbox Opus encoder: 48 kHz stereo interleaved Int16 PCM in, one Opus packet
//! (960 frames, 20 ms, 128 kbps) out each time a full packet of PCM has been gathered.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::{self, NonNull};

use objc2_audio_toolbox::{
    kAudioConverterEncodeBitRate, AudioConverterDispose, AudioConverterFillComplexBuffer,
    AudioConverterNew, AudioConverterRef, AudioConverterSetProperty,
};
use objc2_core_audio_types::{
    kAudioFormatLinearPCM, kAudioFormatOpus, kLinearPCMFormatFlagIsPacked,
    kLinearPCMFormatFlagIsSignedInteger, AudioBuffer, AudioBufferList, AudioStreamBasicDescription,
    AudioStreamPacketDescription,
};

use crate::AudioError;

/// PCM frames per Opus packet (20 ms at 48 kHz).
pub const PACKET_FRAMES: usize = 960;
/// Interleaved channel count of the PCM input and of the Opus stream.
pub const CHANNELS: usize = 2;
/// Sample rate of the PCM input and of the Opus stream, in Hz.
pub const RATE_HZ: f64 = 48_000.0;
/// Encoder bit rate requested from the converter, in bits per second.
pub const OPUS_BPS: u32 = 128_000;
/// Size of the encoded-packet output buffer, in bytes.
pub const OUTPUT_BUFFER_SIZE: usize = 1275;
/// Status the input callback returns once the gathered packet is used up ('nomo').
pub const INPUT_DRAINED: i32 = i32::from_be_bytes(*b"nomo");

/// `kAudio_ParamError`.
const PARAM_ERR: i32 = -50;
/// Interleaved samples in one packet of PCM.
const PACKET_SAMPLES: usize = PACKET_FRAMES * CHANNELS;
/// Bytes in one interleaved PCM frame.
const FRAME_BYTES: usize = CHANNELS * size_of::<i16>();

/// The linear PCM and Opus descriptions share everything but the packet layout.
fn stream_format(
    format: u32,
    flags: u32,
    frame_bytes: usize,
    packet_frames: usize,
    bits: u32,
) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: RATE_HZ,
        mFormatID: format,
        mFormatFlags: flags,
        mBytesPerPacket: frame_bytes as u32,
        mFramesPerPacket: packet_frames as u32,
        mBytesPerFrame: frame_bytes as u32,
        mChannelsPerFrame: CHANNELS as u32,
        mBitsPerChannel: bits,
        mReserved: 0,
    }
}

/// Input format: 48 kHz, 2-channel, signed 16-bit packed interleaved linear PCM.
pub fn pcm_input_format() -> AudioStreamBasicDescription {
    stream_format(
        kAudioFormatLinearPCM,
        kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked,
        FRAME_BYTES,
        1,
        16,
    )
}

/// Output format: 48 kHz, 2-channel Opus with 960 frames per packet.
pub fn opus_output_format() -> AudioStreamBasicDescription {
    stream_format(kAudioFormatOpus, 0, 0, PACKET_FRAMES, 0)
}

/// Opus encoder on an AudioToolbox `AudioConverter`. PCM is gathered until one packet's worth
/// is pending, then encoded in a single converter call.
pub struct PacketEncoder {
    converter: AudioConverterRef,
    /// Interleaved samples waiting for the packet to fill; never grows past one packet.
    pending: Vec<i16>,
    packet: Vec<u8>,
}

// SAFETY: the converter is owned exclusively by this value and only used through `&mut self`;
// AudioConverter objects may be used from any thread as long as calls are not concurrent.
unsafe impl Send for PacketEncoder {}

impl PacketEncoder {
    /// Creates the converter and requests 128 kbps (the bit-rate status is ignored).
    pub fn new() -> Result<Self, AudioError> {
        let mut source = pcm_input_format();
        let mut target = opus_output_format();
        let mut converter: AudioConverterRef = ptr::null_mut();
        // SAFETY: all three pointers point to live, properly aligned locals.
        let status = unsafe {
            AudioConverterNew(
                NonNull::from(&mut source),
                NonNull::from(&mut target),
                NonNull::from(&mut converter),
            )
        };
        if status != 0 || converter.is_null() {
            return Err(AudioError::ConverterNew(status));
        }
        let mut bps = OPUS_BPS;
        // SAFETY: `converter` is valid; the property data is a live u32 of the given size.
        let _ = unsafe {
            AudioConverterSetProperty(
                converter,
                kAudioConverterEncodeBitRate,
                size_of::<u32>() as u32,
                NonNull::from(&mut bps).cast(),
            )
        };
        Ok(Self {
            converter,
            pending: Vec::with_capacity(PACKET_SAMPLES),
            packet: vec![0; OUTPUT_BUFFER_SIZE],
        })
    }

    /// Appends interleaved stereo Int16 PCM and calls `on_packet` for each encoded 960-frame
    /// packet. A trailing sample without its stereo partner is ignored.
    pub fn feed(&mut self, interleaved_int16: &[i16], mut on_packet: impl FnMut(&[u8])) {
        let whole_frames = interleaved_int16.len() / CHANNELS * CHANNELS;
        let mut rest = &interleaved_int16[..whole_frames];
        while !rest.is_empty() {
            let room = PACKET_SAMPLES - self.pending.len();
            let (head, tail) = rest.split_at(room.min(rest.len()));
            self.pending.extend_from_slice(head);
            rest = tail;
            if self.pending.len() == PACKET_SAMPLES {
                if let Some(len) = self.encode_pending() {
                    on_packet(&self.packet[..len]);
                }
                self.pending.clear();
            }
        }
    }

    /// Runs the converter over the pending packet of PCM; returns the encoded length, or
    /// `None` when the converter failed or produced nothing usable.
    fn encode_pending(&mut self) -> Option<usize> {
        let mut source = PcmSource {
            next: self.pending.as_ptr(),
            frames_unread: PACKET_FRAMES,
        };
        let mut packets: u32 = 1;
        // SAFETY: AudioStreamPacketDescription is plain old data; all-zero is a valid value.
        let mut description: AudioStreamPacketDescription = unsafe { core::mem::zeroed() };
        let mut output = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: CHANNELS as u32,
                mDataByteSize: self.packet.len() as u32,
                mData: self.packet.as_mut_ptr().cast(),
            }],
        };
        // SAFETY: the converter is valid; `source`, `output`, the pending PCM and the packet
        // buffer all outlive this synchronous call; `supply_pcm` only reads within `source`.
        let status = unsafe {
            AudioConverterFillComplexBuffer(
                self.converter,
                Some(supply_pcm),
                ptr::from_mut(&mut source).cast(),
                NonNull::from(&mut packets),
                NonNull::from(&mut output),
                &mut description,
            )
        };
        if !matches!(status, 0 | INPUT_DRAINED) || packets == 0 {
            return None;
        }
        let len = description.mDataByteSize as usize;
        (1..=self.packet.len()).contains(&len).then_some(len)
    }
}

impl Drop for PacketEncoder {
    fn drop(&mut self) {
        // SAFETY: the converter was created by AudioConverterNew and is disposed exactly once.
        unsafe {
            AudioConverterDispose(self.converter);
        }
    }
}

/// What is left of the pending packet for the converter to pull.
#[repr(C)]
struct PcmSource {
    next: *const i16,
    frames_unread: usize,
}

impl PcmSource {
    /// Hands out up to `wanted` frames; `None` once nothing is left or nothing was asked for.
    fn take(&mut self, wanted: u32) -> Option<(*const i16, usize)> {
        let frames = (wanted as usize).min(self.frames_unread);
        if frames == 0 {
            return None;
        }
        let start = self.next;
        // SAFETY: `frames <= frames_unread`, so the advanced pointer stays within, or one past
        // the end of, the pending packet.
        self.next = unsafe { start.add(frames * CHANNELS) };
        self.frames_unread -= frames;
        Some((start, frames))
    }
}

/// Converter input callback: lends the next stretch of the pending packet.
unsafe extern "C-unwind" fn supply_pcm(
    _converter: AudioConverterRef,
    packet_count: NonNull<u32>,
    buffers: NonNull<AudioBufferList>,
    _descriptions: *mut *mut AudioStreamPacketDescription,
    context: *mut c_void,
) -> i32 {
    // SAFETY: `context` is the `PcmSource` passed by `encode_pending`, alive for the duration
    // of the AudioConverterFillComplexBuffer call that invokes this callback.
    let Some(source) = (unsafe { context.cast::<PcmSource>().as_mut() }) else {
        return PARAM_ERR;
    };
    // SAFETY: the converter passes valid in/out pointers for the packet count and buffer list.
    let (packet_count, buffers) = unsafe { (&mut *packet_count.as_ptr(), &mut *buffers.as_ptr()) };
    let Some((samples, frames)) = source.take(*packet_count) else {
        *packet_count = 0;
        return INPUT_DRAINED;
    };
    *packet_count = frames as u32;
    buffers.mNumberBuffers = 1;
    buffers.mBuffers[0] = AudioBuffer {
        mNumberChannels: CHANNELS as u32,
        mDataByteSize: (frames * FRAME_BYTES) as u32,
        mData: samples.cast_mut().cast(),
    };
    0
}
