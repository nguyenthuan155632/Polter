//! Conversion of ScreenCaptureKit audio sample buffers (48 kHz stereo Float32, interleaved or
//! planar) to interleaved stereo Int16 PCM.

use core::ptr::{self, NonNull};

use objc2_core_audio_types::{
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM, AudioBuffer,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer,
};

const SCRATCH_INITIAL_SAMPLES: usize = 2048;

/// Two-buffer `AudioBufferList`, large enough for interleaved or planar stereo.
#[repr(C)]
struct StereoBufferList {
    m_number_buffers: u32,
    m_buffers: [AudioBuffer; 2],
}

/// Converts one Float32 sample to Int16 the way the capture path does: clamp to [-1, 1]
/// (a NaN input maps to 1), scale by 32767 and truncate toward zero.
pub fn float_to_int16(v: f32) -> i16 {
    // `min(1, v)` then `max(-1, _)` with comparison semantics that drop a NaN operand.
    let upper = if v < 1.0 { v } else { 1.0 };
    let clamped = if upper >= -1.0 { upper } else { -1.0 };
    (clamped * 32767.0) as i16
}

/// Converts interleaved stereo Float32 samples into `out` (same length).
pub fn convert_interleaved(src: &[f32], out: &mut [i16]) {
    for (o, s) in out.iter_mut().zip(src) {
        *o = float_to_int16(*s);
    }
}

/// Converts planar left/right Float32 channels into interleaved Int16 `out` (2 x frames).
pub fn convert_planar(left: &[f32], right: &[f32], out: &mut [i16]) {
    for (i, (l, r)) in left.iter().zip(right).enumerate() {
        out[i * 2] = float_to_int16(*l);
        out[i * 2 + 1] = float_to_int16(*r);
    }
}

/// Sample-buffer handler of the system-audio stream output, with its reusable Int16 scratch.
pub struct SystemAudioOutput {
    scratch: Vec<i16>,
}

impl Default for SystemAudioOutput {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemAudioOutput {
    /// Creates the handler with a 2048-sample scratch buffer.
    pub fn new() -> Self {
        Self {
            scratch: vec![0; SCRATCH_INITIAL_SAMPLES],
        }
    }

    /// Handles one stream sample buffer; calls `on_pcm` with interleaved Int16 PCM when it is a
    /// valid 48 kHz stereo Float32 audio buffer, and silently ignores anything else.
    pub fn stream_did_output_sample_buffer(
        &mut self,
        sample_buffer: &CMSampleBuffer,
        is_audio: bool,
        on_pcm: impl FnOnce(&[i16]),
    ) {
        if !is_audio {
            return;
        }
        // SAFETY: `sample_buffer` is a live CMSampleBuffer reference.
        let (valid, num_samples) =
            unsafe { (sample_buffer.is_valid(), sample_buffer.num_samples()) };
        if !valid || num_samples <= 0 {
            return;
        }
        // SAFETY: as above.
        let Some(format) = (unsafe { sample_buffer.format_description() }) else {
            return;
        };
        // SAFETY: `format` is a live format description; the call returns null for non-audio.
        let asbd_ptr = unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(&format) };
        if asbd_ptr.is_null() {
            return;
        }
        // SAFETY: non-null pointer into `format`, which is alive for this scope.
        let asbd = unsafe { *asbd_ptr };
        if asbd.mFormatID != kAudioFormatLinearPCM
            || asbd.mBitsPerChannel != 32
            || asbd.mFormatFlags & kAudioFormatFlagIsFloat == 0
            || asbd.mSampleRate != 48_000.0
            || asbd.mChannelsPerFrame != 2
        {
            return;
        }

        let frames = num_samples as usize;
        let needed = frames * 2;
        if self.scratch.len() < needed {
            self.scratch = vec![0; needed];
        }

        let mut list = StereoBufferList {
            m_number_buffers: 0,
            m_buffers: [AudioBuffer {
                mNumberChannels: 0,
                mDataByteSize: 0,
                mData: ptr::null_mut(),
            }; 2],
        };
        // The list size passed must be the exact size the sample buffer needs.
        let mut list_size: usize = 0;
        // SAFETY: size query only; no list or block buffer is requested.
        let status = unsafe {
            sample_buffer.audio_buffer_list_with_retained_block_buffer(
                &mut list_size,
                ptr::null_mut(),
                0,
                None,
                None,
                0,
                ptr::null_mut(),
            )
        };
        if status != 0 || list_size > core::mem::size_of::<StereoBufferList>() {
            return;
        }
        let mut block: *mut CMBlockBuffer = ptr::null_mut();
        // SAFETY: `list` is a writable AudioBufferList-compatible struct at least `list_size`
        // bytes long; `block` receives a +1 reference that is released below.
        let status = unsafe {
            sample_buffer.audio_buffer_list_with_retained_block_buffer(
                ptr::null_mut(),
                (&mut list as *mut StereoBufferList).cast(),
                list_size,
                None,
                None,
                0,
                &mut block,
            )
        };
        // SAFETY: on return `block` is either null or an owned +1 reference.
        let _block_guard = NonNull::new(block).map(|b| unsafe { CFRetained::from_raw(b) });
        if status != 0 {
            return;
        }

        let planar = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
        let expected_buffers = if planar { 2 } else { 1 };
        if list.m_number_buffers != expected_buffers {
            return;
        }
        let float_slice = |buffer: &AudioBuffer, count: usize| -> Option<&[f32]> {
            if buffer.mData.is_null() || (buffer.mDataByteSize as usize) < count * 4 {
                return None;
            }
            // SAFETY: non-null data of at least `count` Float32 samples, kept alive by the
            // retained block buffer for the rest of this call.
            Some(unsafe { core::slice::from_raw_parts(buffer.mData.cast::<f32>(), count) })
        };
        let out = &mut self.scratch[..needed];
        if planar {
            let (Some(left), Some(right)) = (
                float_slice(&list.m_buffers[0], frames),
                float_slice(&list.m_buffers[1], frames),
            ) else {
                return;
            };
            convert_planar(left, right, out);
        } else {
            let Some(interleaved) = float_slice(&list.m_buffers[0], needed) else {
                return;
            };
            convert_interleaved(interleaved, out);
        }
        on_pcm(&self.scratch[..needed]);
    }
}
