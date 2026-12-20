use super::*;

#[test]
fn pacer_drop_matches_c_tests() {
    assert!(!bitrate_dropped(0, 0));
    assert!(!bitrate_dropped(100_000_000, 95_000_001));
    assert!(bitrate_dropped(100_000_000, 95_000_000));
}

#[test]
fn bitrate_rules() {
    assert_eq!(
        effective_bitrate_bps(1_000_000, true, true, false, 0, 0),
        1_000_000
    );
    assert_eq!(
        effective_bitrate_bps(4_000_000, false, false, false, 0, 0),
        3_200_000
    );
    assert_eq!(
        effective_bitrate_bps(1_000_000, false, true, false, 3840 * 2160, 25_000_000),
        5_000_000
    );
    assert_eq!(
        effective_bitrate_bps(1_000_000, false, true, false, 2560 * 1440, 25_000_000),
        3_500_000
    );
    assert_eq!(
        effective_bitrate_bps(1_000_000, false, true, false, 1920 * 1080, 2_000_000),
        2_000_000
    );
    assert_eq!(
        effective_bitrate_bps(1_000_000, false, true, true, 0, 0),
        1_000_000
    );
    assert_eq!(
        live_share_bitrate_bps(4_000_000, false, false, false, 0, 0, 90),
        3_600_000
    );
    assert_eq!(
        live_share_bitrate_bps(4_000_000, false, false, false, 0, 0, 10),
        2_000_000
    );
    assert_eq!(
        live_share_bitrate_bps(4_000_000, false, false, false, 0, 0, 120),
        4_000_000
    );
    assert_eq!(
        live_share_bitrate_bps(4_000_000, false, false, true, 0, 0, 90),
        3_600_000
    );
    assert_eq!(
        live_share_bitrate_bps(1_000_000, false, true, true, 0, 0, 90),
        1_000_000
    );
    assert_eq!(data_rate_limit_bytes(300_000, false), 30_000);
    assert_eq!(data_rate_limit_bytes(4_000_000, false), 375_000);
    assert_eq!(data_rate_limit_bytes(4_000_000, true), 500_000);
    assert_eq!(clamp_target_bitrate(10, 25_000_000), 300_000);
    assert_eq!(clamp_target_bitrate(30_000_000, 25_000_000), 25_000_000);
    assert_eq!(bitrate_cap_bps(None), 25_000_000);
    assert_eq!(bitrate_cap_bps(Some(0)), 1_000_000);
    assert_eq!(bitrate_cap_bps(Some(80)), 50_000_000);
}

#[test]
fn cadence_rules() {
    assert_eq!(polish_fps(1_000_000, true), Some(4));
    assert_eq!(polish_fps(2_000_000, true), Some(5));
    assert_eq!(polish_fps(5_000_000, true), Some(6));
    assert_eq!(polish_fps(6_000_000, true), None);
    assert_eq!(polish_fps(1_000_000, false), Some(3));
    assert_eq!(polish_fps(1_500_000, false), Some(5));
    assert_eq!(polish_fps(3_000_000, false), Some(6));
    assert_eq!(polish_fps(4_000_000, false), None);
    assert_eq!(
        expected_frame_rate(true, false, true, false, 60, 1_000_000, false),
        (3, true)
    );
    assert_eq!(
        expected_frame_rate(true, false, true, false, 60, 9_000_000, false),
        (60, true)
    );
    assert_eq!(
        expected_frame_rate(false, true, false, false, 60, 1_000_000, false),
        (6, true)
    );
    assert_eq!(
        expected_frame_rate(false, true, false, true, 60, 3_000_000, false),
        (12, true)
    );
    assert_eq!(
        expected_frame_rate(false, true, false, false, 60, 3_000_000, false),
        (60, false)
    );
    assert_eq!(
        expected_frame_rate(false, false, true, false, 30, 100, true),
        (30, false)
    );
    assert_eq!(clamped_frame_duration_ns(0, 5, 60, false), 16_666_666);
    assert_eq!(
        clamped_frame_duration_ns(1_000, 1_000_000_000, 60, false),
        33_333_332
    );
    assert_eq!(
        clamped_frame_duration_ns(1_000, 1_000_000_000, 60, true),
        250_000_000
    );
    assert_eq!(
        clamped_frame_duration_ns(1_000, 2_000_000, 60, true),
        16_666_666
    );
    assert_eq!(
        clamped_frame_duration_ns(5_000, 1_000, 0, false),
        1_000_000_000
    );
}

#[test]
fn refcon_and_timestamps() {
    let packed = pack_source_refcon(123_456, true);
    assert_eq!(unpack_source_refcon(packed), (true, 123_456));
    assert_eq!(
        unpack_source_refcon(pack_source_refcon(7, false)),
        (false, 7)
    );
    assert_eq!(encode_cost_ns(10, 15), 5_000);
    assert_eq!(encode_cost_ns(0, 15), 0);
    assert_eq!(encode_cost_ns(20, 15), 0);
    assert_eq!(rtp_timestamp_90khz_from_ns(1_000_000_000), 90_000);
    assert_eq!(
        rtp_timestamp_90khz_from_ns(100_000_000_000_000),
        9_000_000_000u64 as u32
    );
}

#[test]
fn hevc_parameter_sets() {
    let vps = [0x40u8, 0x01, 0xAA];
    let sps = [0x42u8, 0x01, 0xBB];
    let sps2 = [0x42u8, 0x01, 0xCC];
    let pps = [0x44u8, 0x01];
    let sei = [0x4Eu8, 0x01];
    let short = [0x40u8];
    let sets: Vec<&[u8]> = vec![&short, &sei, &sps, &vps, &sps2, &pps];
    let (v, s, p) = select_hevc_parameter_sets(&sets);
    assert_eq!(v, Some(&vps[..]));
    assert_eq!(s, Some(&sps[..]));
    assert_eq!(p, Some(&pps[..]));
    assert_eq!(hevc_nal_type(0x26), 19);
}

#[test]
fn avcc_units() {
    let data = [0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 1, 0x41];
    assert_eq!(
        avcc_nal_units(&data),
        Some(vec![&data[4..6], &data[10..11]])
    );
    assert_eq!(avcc_nal_units(&data[..9]), None);
    assert_eq!(avcc_nal_units(&[]), Some(vec![]));
}

#[test]
fn data_channel_classes() {
    assert_eq!(
        classify_data_channel_message(&[0x01, 0x00]),
        DataChannelMessage::Control
    );
    assert_eq!(
        classify_data_channel_message(&[0x06]),
        DataChannelMessage::Control
    );
    assert_eq!(
        classify_data_channel_message(b"video-ready"),
        DataChannelMessage::PictureReady
    );
    assert_eq!(
        classify_data_channel_message(b"request-keyframe"),
        DataChannelMessage::RequestKeyframe
    );
    assert_eq!(
        classify_data_channel_message(b"{\"a\":1}"),
        DataChannelMessage::Control
    );
    assert_eq!(
        classify_data_channel_message(b""),
        DataChannelMessage::Control
    );
    assert_eq!(
        cursor_shape_message("ew-resize"),
        "{\"type\":\"cursor-shape\",\"cursor\":\"ew-resize\"}"
    );
}

#[test]
fn display_flags() {
    assert!(!display_change_needs_restart(
        DISPLAY_BEGIN_CONFIGURATION | (1 << 4)
    ));
    assert!(display_change_needs_restart(1 << 5));
    assert!(!display_change_needs_restart(1 << 3));
    assert!(display_change_needs_restart((1 << 11) | (1 << 3)));
}

#[test]
fn capture_timing() {
    assert_eq!(active_frame_interval_ms(60, 0), 17);
    assert_eq!(active_frame_interval_ms(0, 0), 1000);
    assert_eq!(active_frame_interval_ms(60, 40), 40);
    assert_eq!(post_stop_quiet_delay_ms(17, true), 46);
    assert_eq!(post_stop_quiet_delay_ms(5, true), 30);
    assert_eq!(post_stop_quiet_delay_ms(17, false), 30);
    assert_eq!(settle_delay_ms(0, 46), 46);
    assert_eq!(settle_delay_ms(0, 10), 28);
    assert_eq!(settle_delay_ms(8, 99), 120);
    assert_eq!(submission_timestamp_ns(10_000_000, 5), 11_000_000);
    assert_eq!(submission_timestamp_ns(0, 50_000_000), 50_000_000);
}

#[test]
fn cursor_messages_follow_state() {
    let mut sent = CursorSent::default();
    assert!(cursor_messages(&mut sent, CursorReport::Shape("default")).is_empty());
    assert_eq!(
        cursor_messages(&mut sent, CursorReport::Shape("text")),
        vec![cursor_shape_message("text")]
    );
    assert_eq!(
        cursor_messages(&mut sent, CursorReport::InVideo),
        vec!["{\"type\":\"cursor-embedded\",\"embedded\":true}".to_string()]
    );
    assert!(cursor_messages(&mut sent, CursorReport::InVideo).is_empty());
    assert_eq!(
        cursor_messages(&mut sent, CursorReport::Shape("default")),
        vec![
            cursor_embedded_message(false),
            cursor_shape_message("default")
        ]
    );
}

#[test]
fn cursor_pictures_go_to_a_viewer_once() {
    let image = |id: u64| {
        CursorReport::Image(std::sync::Arc::new(CursorImage {
            id,
            hot_x: 3,
            hot_y: 4,
            png_base64: "iVBO".into(),
            scale: CURSOR_SCALE_ONE,
        }))
    };
    let mut sent = CursorSent::default();
    assert_eq!(
        cursor_messages(&mut sent, CursorReport::InVideo),
        vec![cursor_embedded_message(true)]
    );
    assert_eq!(
        cursor_messages(&mut sent, image(0xab)),
        vec![
            cursor_embedded_message(false),
            "{\"type\":\"cursor-image\",\"id\":\"00000000000000ab\",\"x\":3,\"y\":4,\"png\":\"iVBO\"}"
                .to_string()
        ]
    );
    assert!(cursor_messages(&mut sent, image(0xab)).is_empty());
    assert_eq!(cursor_messages(&mut sent, image(0xcd)).len(), 1);
    // A picture sent before is named only.
    assert_eq!(
        cursor_messages(&mut sent, image(0xab)),
        vec!["{\"type\":\"cursor-image\",\"id\":\"00000000000000ab\"}".to_string()]
    );
    assert_eq!(
        cursor_messages(&mut sent, CursorReport::Shape("text")),
        vec![cursor_shape_message("text")]
    );
    // The oldest pictures are sent in full again once many others came after them.
    for id in 1..=40 {
        cursor_messages(&mut sent, image(id));
    }
    assert!(cursor_messages(&mut sent, image(0xab))[0].contains("png"));
    assert!(!cursor_messages(&mut sent, image(40))[0].contains("png"));
}

#[test]
fn cursor_pictures_carry_their_scale() {
    let image = |scale: u32| CursorImage {
        id: 0xab,
        hot_x: 6,
        hot_y: 8,
        png_base64: "iVBO".into(),
        scale,
    };
    let head =
        "{\"type\":\"cursor-image\",\"id\":\"00000000000000ab\",\"x\":6,\"y\":8,\"png\":\"iVBO\"";
    assert_eq!(
        cursor_image_message(&image(CURSOR_SCALE_ONE), true),
        format!("{head}}}")
    );
    assert_eq!(
        cursor_image_message(&image(240), true),
        format!("{head},\"scale\":2}}")
    );
    assert_eq!(
        cursor_image_message(&image(180), true),
        format!("{head},\"scale\":1.5}}")
    );
    assert_eq!(
        cursor_image_message(&image(150), true),
        format!("{head},\"scale\":1.25}}")
    );
    // Named by id only, the scale stays with the picture the viewer keeps.
    assert_eq!(
        cursor_image_message(&image(240), false),
        "{\"type\":\"cursor-image\",\"id\":\"00000000000000ab\"}"
    );
}
