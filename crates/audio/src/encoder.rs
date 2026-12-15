//! AudioToolbox Opus encoder: 48 kHz stereo interleaved Int16 PCM in, one Opus packet
//! (960 frames, 20 ms, 128 kbps) out per accumulated frame.

use core::ffi::c_void;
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
pub const FRAME_COUNT_PER_PACKET: usize = 960;
/// Interleaved channel count of the PCM input and of the Opus stream.
pub const CHANNELS: usize = 2;
/// Sample rate of the PCM input and of the Opus stream, in Hz.
pub const SAMPLE_RATE: f64 = 48_000.0;
/// Encoder bit rate requested from the converter, in bits per second.
pub const BIT_RATE: u32 = 128_000;
/// Size of the encoded-packet output buffer, in bytes.
pub const OUTPUT_BUFFER_SIZE: usize = 1275;
/// Status the input callback returns when the accumulated frame is used up ('nomo').
pub const K_NO_MORE_AUDIO_DATA: i32 = 0x6E6F_6D6F;
const K_AUDIO_PARAM_ERROR: i32 = -50;
const NO_ERR: i32 = 0;

#[repr(C)]
struct FillContext {
    base: *mut i16,
    total_frames: usize,
    offset: usize,
}

/// Opus encoder on an AudioToolbox `AudioConverter`, with a one-packet PCM accumulator.
pub struct OpusEncoder {
    converter: AudioConverterRef,
    pcm_accum: Vec<i16>,
    accum_frames: usize,
    output_buf: Vec<u8>,
}

// SAFETY: the converter is owned exclusively by this value and only used through `&mut self`;
// AudioConverter objects may be used from any thread as long as calls are not concurrent.
unsafe impl Send for OpusEncoder {}

/// Input format: 48 kHz, 2-channel, signed 16-bit packed interleaved linear PCM.
pub fn pcm_input_format() -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: SAMPLE_RATE,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked,
        mBytesPerPacket: (CHANNELS * 2) as u32,
        mFramesPerPacket: 1,
        mBytesPerFrame: (CHANNELS * 2) as u32,
        mChannelsPerFrame: CHANNELS as u32,
        mBitsPerChannel: 16,
        mReserved: 0,
    }
}

/// Output format: 48 kHz, 2-channel Opus with 960 frames per packet.
pub fn opus_output_format() -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: SAMPLE_RATE,
        mFormatID: kAudioFormatOpus,
        mFormatFlags: 0,
        mBytesPerPacket: 0,
        mFramesPerPacket: FRAME_COUNT_PER_PACKET as u32,
        mBytesPerFrame: 0,
        mChannelsPerFrame: CHANNELS as u32,
        mBitsPerChannel: 0,
        mReserved: 0,
    }
}

impl OpusEncoder {
    /// Creates the converter and requests 128 kbps (the bit-rate status is ignored).
    pub fn new() -> Result<Self, AudioError> {
        let mut in_desc = pcm_input_format();
        let mut out_desc = opus_output_format();
        let mut conv: AudioConverterRef = ptr::null_mut();
        // SAFETY: all three pointers point to live, properly aligned locals.
        let status = unsafe {
            AudioConverterNew(
                NonNull::from(&mut in_desc),
                NonNull::from(&mut out_desc),
                NonNull::from(&mut conv),
            )
        };
        if status != NO_ERR {
            return Err(AudioError::ConverterNew(status));
        }
        if conv.is_null() {
            return Err(AudioError::ConverterNew(status));
        }
        let mut bitrate: u32 = BIT_RATE;
        // SAFETY: `conv` is a valid converter; the property data is a live u32 of the given size.
        let _ = unsafe {
            AudioConverterSetProperty(
                conv,
                kAudioConverterEncodeBitRate,
                core::mem::size_of::<u32>() as u32,
                NonNull::from(&mut bitrate).cast(),
            )
        };
        Ok(Self {
            converter: conv,
            pcm_accum: vec![0; FRAME_COUNT_PER_PACKET * CHANNELS],
            accum_frames: 0,
            output_buf: vec![0; OUTPUT_BUFFER_SIZE],
        })
    }

    /// Appends interleaved stereo Int16 PCM and calls `on_packet` for each encoded 960-frame packet.
    pub fn push_pcm(&mut self, interleaved_int16: &[i16], mut on_packet: impl FnMut(&[u8])) {
        let total_in_frames = interleaved_int16.len() / CHANNELS;
        if total_in_frames == 0 {
            return;
        }
        let mut in_frame_offset = 0;
        while in_frame_offset < total_in_frames {
            let needed = FRAME_COUNT_PER_PACKET - self.accum_frames;
            let copy_frames = needed.min(total_in_frames - in_frame_offset);
            let dst = self.accum_frames * CHANNELS;
            let src = in_frame_offset * CHANNELS;
            let count = copy_frames * CHANNELS;
            self.pcm_accum[dst..dst + count].copy_from_slice(&interleaved_int16[src..src + count]);
            self.accum_frames += copy_frames;
            in_frame_offset += copy_frames;

            if self.accum_frames == FRAME_COUNT_PER_PACKET {
                self.encode_accumulated_frame(&mut on_packet);
                self.accum_frames = 0;
            }
        }
    }

    fn encode_accumulated_frame(&mut self, on_packet: &mut impl FnMut(&[u8])) {
        let mut out_packet_count: u32 = 1;
        // SAFETY: AudioStreamPacketDescription is plain old data; all-zero is a valid value.
        let mut out_packet_desc: AudioStreamPacketDescription = unsafe { core::mem::zeroed() };
        let out_cap = self.output_buf.len() as u32;
        let mut ctx = FillContext {
            base: self.pcm_accum.as_mut_ptr(),
            total_frames: FRAME_COUNT_PER_PACKET,
            offset: 0,
        };
        let mut out_list = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: CHANNELS as u32,
                mDataByteSize: out_cap,
                mData: self.output_buf.as_mut_ptr().cast(),
            }],
        };
        // SAFETY: the converter is valid; `ctx`, `out_list`, the PCM accumulator and the output
        // buffer all outlive this synchronous call; `fill_input` only reads within `ctx`.
        let status = unsafe {
            AudioConverterFillComplexBuffer(
                self.converter,
                Some(fill_input),
                (&mut ctx as *mut FillContext).cast(),
                NonNull::from(&mut out_packet_count),
                NonNull::from(&mut out_list),
                &mut out_packet_desc,
            )
        };

        if !(status == NO_ERR || status == K_NO_MORE_AUDIO_DATA) || out_packet_count == 0 {
            return;
        }
        let encoded_bytes = out_packet_desc.mDataByteSize as usize;
        if encoded_bytes == 0 || encoded_bytes > self.output_buf.len() {
            return;
        }
        on_packet(&self.output_buf[..encoded_bytes]);
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        // SAFETY: the converter was created by AudioConverterNew and is disposed exactly once.
        unsafe {
            AudioConverterDispose(self.converter);
        }
    }
}

unsafe extern "C-unwind" fn fill_input(
    _converter: AudioConverterRef,
    io_number_data_packets: NonNull<u32>,
    io_data: NonNull<AudioBufferList>,
    _out_packet_desc: *mut *mut AudioStreamPacketDescription,
    in_user_data: *mut c_void,
) -> i32 {
    if in_user_data.is_null() {
        return K_AUDIO_PARAM_ERROR;
    }
    // SAFETY: `in_user_data` is the `FillContext` passed by `encode_accumulated_frame`, alive
    // for the duration of the AudioConverterFillComplexBuffer call that invokes this callback.
    let c = unsafe { &mut *in_user_data.cast::<FillContext>() };
    // SAFETY: the converter passes valid in/out pointers for the packet count and buffer list.
    let packets = unsafe { &mut *io_number_data_packets.as_ptr() };
    // SAFETY: as above.
    let data = unsafe { &mut *io_data.as_ptr() };
    let remaining = c.total_frames as isize - c.offset as isize;
    if remaining <= 0 {
        *packets = 0;
        return K_NO_MORE_AUDIO_DATA;
    }
    let requested = *packets as isize;
    let to_provide = requested.max(0).min(remaining);
    if to_provide <= 0 {
        *packets = 0;
        return K_NO_MORE_AUDIO_DATA;
    }
    let to_provide = to_provide as usize;
    let sample_offset = c.offset * CHANNELS;
    let byte_count = (to_provide * CHANNELS * 2) as u32;
    *packets = to_provide as u32;
    data.mNumberBuffers = 1;
    data.mBuffers[0].mNumberChannels = CHANNELS as u32;
    data.mBuffers[0].mDataByteSize = byte_count;
    // SAFETY: `sample_offset` is within the 960-frame accumulator because offset < total_frames.
    data.mBuffers[0].mData = unsafe { c.base.add(sample_offset) }.cast();
    c.offset += to_provide;
    NO_ERR
}
