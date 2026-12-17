use core::ffi::c_void;
use core::ptr::{self, NonNull};
use std::sync::{Arc, Mutex};

use objc2_audio_toolbox::{
    AudioConverterDispose, AudioConverterFillComplexBuffer, AudioConverterNew, AudioConverterRef,
};
use objc2_core_audio_types::{
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatFlagIsPacked,
    kAudioFormatLinearPCM, AudioBuffer, AudioBufferList, AudioStreamBasicDescription,
    AudioStreamPacketDescription,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    CMAudioFormatDescriptionCreate, CMAudioSampleBufferCreateWithPacketDescriptions,
    CMFormatDescription, CMSampleBuffer, CMTime,
};

use crate::tests::{recording_sink, MS};
use crate::*;

struct DecodeInput {
    packet: Vec<u8>,
    consumed: bool,
    desc: AudioStreamPacketDescription,
}

unsafe extern "C-unwind" fn decode_input(
    _converter: AudioConverterRef,
    io_number_data_packets: NonNull<u32>,
    io_data: NonNull<AudioBufferList>,
    out_packet_desc: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> i32 {
    // SAFETY: `user` is the `DecodeInput` owned by `OpusDecoder::decode` during this call.
    let input = unsafe { &mut *user.cast::<DecodeInput>() };
    // SAFETY: valid pointers provided by the converter.
    let packets = unsafe { &mut *io_number_data_packets.as_ptr() };
    // SAFETY: as above.
    let data = unsafe { &mut *io_data.as_ptr() };
    if input.consumed {
        *packets = 0;
        return INPUT_DRAINED;
    }
    input.consumed = true;
    *packets = 1;
    data.mNumberBuffers = 1;
    data.mBuffers[0].mNumberChannels = 2;
    data.mBuffers[0].mDataByteSize = input.packet.len() as u32;
    data.mBuffers[0].mData = input.packet.as_mut_ptr().cast();
    input.desc = AudioStreamPacketDescription {
        mStartOffset: 0,
        mVariableFramesInPacket: 0,
        mDataByteSize: input.packet.len() as u32,
    };
    if !out_packet_desc.is_null() {
        // SAFETY: the converter asks for a packet description through this out pointer.
        unsafe { *out_packet_desc = &mut input.desc };
    }
    0
}

/// AudioConverter Opus decoder to 48 kHz stereo interleaved Int16.
pub(crate) struct OpusDecoder {
    converter: AudioConverterRef,
}

impl OpusDecoder {
    pub(crate) fn new() -> Self {
        let mut opus_side = opus_output_format();
        let mut pcm_side = pcm_input_format();
        let mut conv: AudioConverterRef = ptr::null_mut();
        // SAFETY: pointers to live locals.
        let status = unsafe {
            AudioConverterNew(
                NonNull::from(&mut opus_side),
                NonNull::from(&mut pcm_side),
                NonNull::from(&mut conv),
            )
        };
        assert_eq!(status, 0, "Opus decoder AudioConverterNew failed");
        Self { converter: conv }
    }

    pub(crate) fn decode(&mut self, packet: &[u8]) -> Vec<i16> {
        let mut input = DecodeInput {
            packet: packet.to_vec(),
            consumed: false,
            desc: AudioStreamPacketDescription {
                mStartOffset: 0,
                mVariableFramesInPacket: 0,
                mDataByteSize: 0,
            },
        };
        let mut out = vec![0i16; 4096 * 2];
        let mut frames: u32 = 4096;
        let mut list = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: 2,
                mDataByteSize: (out.len() * 2) as u32,
                mData: out.as_mut_ptr().cast(),
            }],
        };
        // SAFETY: all buffers outlive the synchronous call; `decode_input` matches the proc ABI.
        let status = unsafe {
            AudioConverterFillComplexBuffer(
                self.converter,
                Some(decode_input),
                (&mut input as *mut DecodeInput).cast(),
                NonNull::from(&mut frames),
                NonNull::from(&mut list),
                ptr::null_mut(),
            )
        };
        assert!(
            status == 0 || status == INPUT_DRAINED,
            "decode failed: {status}"
        );
        out.truncate(frames as usize * 2);
        out
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: converter created by AudioConverterNew, disposed once.
        unsafe {
            AudioConverterDispose(self.converter);
        }
    }
}

#[test]
fn audio_toolbox_formats() {
    assert_eq!(INPUT_DRAINED, i32::from_be_bytes(*b"nomo"));
    let i = pcm_input_format();
    assert_eq!(
        (
            i.mFormatID,
            i.mBytesPerPacket,
            i.mFramesPerPacket,
            i.mBytesPerFrame
        ),
        (kAudioFormatLinearPCM, 4, 1, 4)
    );
    assert_eq!(
        (i.mChannelsPerFrame, i.mBitsPerChannel, i.mFormatFlags),
        (2, 16, 0x4 | 0x8)
    );
    let o = opus_output_format();
    assert_eq!(o.mFormatID, u32::from_be_bytes(*b"opus"));
    assert_eq!(
        (o.mFramesPerPacket, o.mChannelsPerFrame, o.mFormatFlags),
        (960, 2, 0)
    );
    assert_eq!(
        (o.mBytesPerPacket, o.mBytesPerFrame, o.mBitsPerChannel),
        (0, 0, 0)
    );
}

#[test]
fn float_to_int16_clamps_and_truncates() {
    assert_eq!(float_to_int16(0.0), 0);
    assert_eq!(float_to_int16(1.0), 32767);
    assert_eq!(float_to_int16(-1.0), -32767);
    assert_eq!(float_to_int16(3.0), 32767);
    assert_eq!(float_to_int16(-3.0), -32767);
    assert_eq!(float_to_int16(0.5), 16383);
    assert_eq!(float_to_int16(-0.5), -16383);
    assert_eq!(float_to_int16(f32::NAN), 32767);
    assert_eq!(float_to_int16(f32::INFINITY), 32767);
    assert_eq!(float_to_int16(f32::NEG_INFINITY), -32767);
}

#[test]
fn planar_and_interleaved_conversion() {
    let mut out = [0i16; 4];
    convert_planar(&[0.5, -1.0], &[1.0, 0.25], &mut out);
    assert_eq!(out, [16383, 32767, -32767, 8191]);
    convert_interleaved(&[0.5, 1.0, -1.0, 0.25], &mut out);
    assert_eq!(out, [16383, 32767, -32767, 8191]);
}

// ---------------------------------------------------------------------------------------------
// CMSampleBuffer conversion

#[repr(C)]
struct TwoBufferList {
    buffer_total: u32,
    channel_bufs: [AudioBuffer; 2],
}

fn float_asbd(sample_rate: f64, planar: bool) -> AudioStreamBasicDescription {
    let bytes_per_frame = if planar { 4 } else { 8 };
    AudioStreamBasicDescription {
        mSampleRate: sample_rate,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat
            | kAudioFormatFlagIsPacked
            | if planar {
                kAudioFormatFlagIsNonInterleaved
            } else {
                0
            },
        mBytesPerPacket: bytes_per_frame,
        mFramesPerPacket: 1,
        mBytesPerFrame: bytes_per_frame,
        mChannelsPerFrame: 2,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

/// Builds an audio CMSampleBuffer holding `channels` (one slice interleaved, two planar).
fn make_sample_buffer(
    mut asbd: AudioStreamBasicDescription,
    frames: usize,
    channels: &mut [Vec<f32>],
) -> CFRetained<CMSampleBuffer> {
    let mut format: *const CMFormatDescription = ptr::null();
    // SAFETY: valid ASBD and out pointer; no layout, cookie or extensions.
    let status = unsafe {
        CMAudioFormatDescriptionCreate(
            None,
            NonNull::from(&mut asbd),
            0,
            ptr::null(),
            0,
            ptr::null(),
            None,
            NonNull::from(&mut format),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: +1 reference returned by the create call.
    let format = unsafe { CFRetained::from_raw(NonNull::new(format.cast_mut()).unwrap()) };
    let mut sample: *mut CMSampleBuffer = ptr::null_mut();
    // SAFETY: valid format and out pointer; data is attached below.
    let status = unsafe {
        CMAudioSampleBufferCreateWithPacketDescriptions(
            None,
            None,
            false,
            None,
            ptr::null_mut(),
            &format,
            frames as isize,
            CMTime::new(0, 48_000),
            ptr::null(),
            NonNull::from(&mut sample),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: +1 reference returned by the create call.
    let sample = unsafe { CFRetained::from_raw(NonNull::new(sample).unwrap()) };
    let empty = AudioBuffer {
        mNumberChannels: 0,
        mDataByteSize: 0,
        mData: ptr::null_mut(),
    };
    let mut list = TwoBufferList {
        buffer_total: channels.len() as u32,
        channel_bufs: [empty; 2],
    };
    let per_buffer_channels = if channels.len() == 1 { 2 } else { 1 };
    for (i, ch) in channels.iter_mut().enumerate() {
        list.channel_bufs[i] = AudioBuffer {
            mNumberChannels: per_buffer_channels,
            mDataByteSize: (ch.len() * 4) as u32,
            mData: ch.as_mut_ptr().cast(),
        };
    }
    // SAFETY: the list describes live buffers; the call copies them into a block buffer.
    let status = unsafe {
        sample.set_data_buffer_from_audio_buffer_list(
            None,
            None,
            0,
            NonNull::from(&mut list).cast(),
        )
    };
    assert_eq!(status, 0);
    sample
}

#[test]
fn sample_buffer_interleaved_float_is_converted() {
    let frames = 480;
    let data: Vec<f32> = (0..frames * 2).map(|i| (i as f32 / 480.0) - 1.0).collect();
    let mut channels = vec![data.clone()];
    let sb = make_sample_buffer(float_asbd(48_000.0, false), frames, &mut channels);
    let mut output = PcmExtractor::new();
    let mut got = None;
    output.stream_did_output_sample_buffer(&sb, true, |pcm| got = Some(pcm.to_vec()));
    let got = got.expect("pcm delivered");
    let expected: Vec<i16> = data.iter().map(|v| float_to_int16(*v)).collect();
    assert_eq!(got, expected);
}

#[test]
fn sample_buffer_planar_float_is_interleaved() {
    // Larger than the initial 2048-sample scratch, so the scratch grows.
    let frames = 1_500;
    let left: Vec<f32> = (0..frames).map(|i| (i as f32 * 0.001).sin()).collect();
    let right: Vec<f32> = (0..frames)
        .map(|i| -(i as f32 * 0.002).cos() * 1.5)
        .collect();
    let mut channels = vec![left.clone(), right.clone()];
    let sb = make_sample_buffer(float_asbd(48_000.0, true), frames, &mut channels);
    let mut output = PcmExtractor::new();
    let mut got = None;
    output.stream_did_output_sample_buffer(&sb, true, |pcm| got = Some(pcm.to_vec()));
    let got = got.expect("pcm delivered");
    assert_eq!(got.len(), frames * 2);
    for i in 0..frames {
        assert_eq!(got[i * 2], float_to_int16(left[i]));
        assert_eq!(got[i * 2 + 1], float_to_int16(right[i]));
    }
}

#[test]
fn sample_buffer_wrong_type_or_format_is_ignored() {
    let frames = 480;
    let mut output = PcmExtractor::new();
    let mut calls = 0;

    let mut channels = vec![vec![0.25f32; frames * 2]];
    let sb = make_sample_buffer(float_asbd(48_000.0, false), frames, &mut channels);
    output.stream_did_output_sample_buffer(&sb, false, |_| calls += 1);
    assert_eq!(calls, 0);

    let mut channels = vec![vec![0.25f32; frames * 2]];
    let sb = make_sample_buffer(float_asbd(44_100.0, false), frames, &mut channels);
    output.stream_did_output_sample_buffer(&sb, true, |_| calls += 1);
    assert_eq!(calls, 0);
}

#[test]
fn sample_buffer_feeds_pipeline_end_to_end() {
    let (sent, sink) = recording_sink();
    let pipeline = AudioPipeline::new(false, Some(sink));
    pipeline.enable_encoder_at(0);
    let mut output = PcmExtractor::new();
    let frames = 480;
    for n in 0..100u64 {
        let data: Vec<f32> = (0..frames * 2)
            .map(|i| {
                let t = (n as usize * frames + i / 2) as f32;
                (t * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin() * 0.4
            })
            .collect();
        let mut channels = vec![data];
        let sb = make_sample_buffer(float_asbd(48_000.0, false), frames, &mut channels);
        output.stream_did_output_sample_buffer(&sb, true, |pcm| {
            pipeline.push_audio_pcm_at(pcm, (n + 1) * 10 * MS)
        });
    }
    let sent = sent.lock().unwrap().clone();
    assert!(sent.len() >= 45, "{} packets", sent.len());
    for (i, (_, ts)) in sent.iter().enumerate() {
        assert_eq!(*ts, i as u32 * 960);
    }
}

#[test]
fn stream_output_object_forwards_audio_pcm() {
    use objc2::msg_send;
    use objc2_screen_capture_kit::{SCStream, SCStreamOutputType};

    let received: Arc<Mutex<Vec<i16>>> = Arc::new(Mutex::new(Vec::new()));
    let r = received.clone();
    let output = super::capture::StreamOutput::new(Box::new(move |pcm: &[i16]| {
        r.lock().unwrap().extend_from_slice(pcm);
    }));
    let frames = 480;
    let mut channels = vec![vec![0.5f32; frames * 2]];
    let sb = make_sample_buffer(float_asbd(48_000.0, false), frames, &mut channels);
    let no_stream: *const SCStream = ptr::null();
    // SAFETY: the method ignores its stream argument; the sample buffer is valid.
    unsafe {
        let _: () = msg_send![&*output, stream: no_stream, didOutputSampleBuffer: &*sb, ofType: SCStreamOutputType::Screen];
    }
    assert!(received.lock().unwrap().is_empty());
    // SAFETY: as above.
    unsafe {
        let _: () = msg_send![&*output, stream: no_stream, didOutputSampleBuffer: &*sb, ofType: SCStreamOutputType::Audio];
    }
    assert_eq!(*received.lock().unwrap(), vec![16383i16; frames * 2]);
}
