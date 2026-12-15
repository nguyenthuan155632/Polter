//! Adapters handing encoded video frames and Opus packets to the RTC engine session.

use std::sync::Arc;

use polter_audio::OpusPacketSink;
use polter_media::{VideoCodec, VideoFrame, VideoFrameSink};
use polter_rtc::Session;

/// Video sink calling the engine's `send_video_frame_ex`.
#[derive(Debug, Clone)]
pub struct RtcVideoSink(pub Arc<Session>);

fn part(bytes: Option<&[u8]>, len: usize) -> &[u8] {
    bytes.map_or(&[], |b| &b[..len.min(b.len())])
}

/// Converts the encoder's frame to the engine's frame, field for field.
fn rtc_frame<'a>(frame: &VideoFrame<'a>) -> polter_rtc::VideoFrame<'a> {
    polter_rtc::VideoFrame {
        codec: match frame.codec {
            VideoCodec::H264 => polter_rtc::VideoCodec::H264,
            VideoCodec::H265 => polter_rtc::VideoCodec::H265,
        },
        data: &frame.data[..frame.len.min(frame.data.len())],
        is_avcc: frame.is_avcc != 0,
        rtp_timestamp_90khz: frame.rtp_timestamp_90khz,
        is_keyframe: frame.is_keyframe != 0,
        vps: part(frame.vps, frame.vps_len),
        sps: part(frame.sps, frame.sps_len),
        pps: part(frame.pps, frame.pps_len),
    }
}

impl VideoFrameSink for RtcVideoSink {
    fn send_video_frame_ex(&self, frame: &VideoFrame<'_>) -> i32 {
        match self.0.send_video_frame_ex(&rtc_frame(frame)) {
            Ok(packets) => i32::try_from(packets).unwrap_or(i32::MAX),
            Err(error) => error.code(),
        }
    }
}

/// Opus sink calling the engine's `send_audio_packet`.
#[derive(Debug, Clone)]
pub struct RtcAudioSink(pub Arc<Session>);

impl OpusPacketSink for RtcAudioSink {
    fn on_opus_packet(&mut self, opus_data: &[u8], rtp_ts_48khz: u32) -> i32 {
        match self.0.send_audio_packet(opus_data, rtp_ts_48khz) {
            Ok(()) => 0,
            Err(error) => error.code(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_conversion_is_field_for_field() {
        let data = [0u8, 0, 0, 2, 0x65, 0x88, 0xFF];
        let sps = [0x67u8, 0x42, 0xE0];
        let pps = [0x68u8, 0xCE];
        let frame = VideoFrame {
            codec: VideoCodec::H264,
            data: &data,
            len: 6,
            is_avcc: 1,
            rtp_timestamp_90khz: 90_000,
            is_keyframe: 1,
            vps: None,
            vps_len: 0,
            sps: Some(&sps),
            sps_len: 3,
            pps: Some(&pps),
            pps_len: 1,
        };
        let f = rtc_frame(&frame);
        assert_eq!(f.codec, polter_rtc::VideoCodec::H264);
        assert_eq!(f.data, &data[..6]);
        assert!(f.is_avcc && f.is_keyframe);
        assert_eq!(f.rtp_timestamp_90khz, 90_000);
        assert!(f.vps.is_empty());
        assert_eq!(f.sps, &sps);
        assert_eq!(f.pps, &pps[..1]);

        let hevc = VideoFrame {
            codec: VideoCodec::H265,
            is_avcc: 0,
            is_keyframe: 0,
            sps: None,
            sps_len: 0,
            pps: None,
            pps_len: 0,
            ..frame
        };
        let f = rtc_frame(&hevc);
        assert_eq!(f.codec, polter_rtc::VideoCodec::H265);
        assert!(!f.is_avcc && !f.is_keyframe);
        assert!(f.sps.is_empty() && f.pps.is_empty());
    }
}
