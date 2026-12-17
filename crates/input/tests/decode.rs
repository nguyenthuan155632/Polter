//! Decoding of the binary frames and JSON messages the viewer sends, on every system.

use polter_input::*;

#[allow(clippy::too_many_arguments)]
fn make_wheel_frame(
    mods: u8,
    pixel_units: bool,
    has_position: bool,
    x: u16,
    y: u16,
    dx: f32,
    dy: f32,
) -> Vec<u8> {
    let flags = u8::from(pixel_units) | (u8::from(has_position) << 1);
    let mut data = vec![0x04, mods, flags];
    data.extend_from_slice(&x.to_le_bytes());
    data.extend_from_slice(&y.to_le_bytes());
    data.extend_from_slice(&dx.to_bits().to_le_bytes());
    data.extend_from_slice(&dy.to_bits().to_le_bytes());
    data
}

fn pointer_fields(
    m: &JsonInputMessage,
) -> (
    f64,
    f64,
    PointerAction,
    i64,
    u32,
    Option<i64>,
    Option<i64>,
    i64,
) {
    match *m {
        JsonInputMessage::Pointer {
            x,
            y,
            action,
            buttons,
            seq,
            button,
            click_run,
            modifiers,
        } => (x, y, action, buttons, seq, button, click_run, modifiers),
        ref other => panic!("not a pointer message: {other:?}"),
    }
}

fn parse_json(text: &str) -> JsonInputMessage {
    decode_json_input(text.as_bytes()).unwrap()
}

#[test]
fn decode_mouse_move() {
    let bytes = [0x01, 0x05, 0x00, 0x80, 0xFF, 0xFF, 0x04, 0x03, 0x02, 0x01];
    assert_eq!(
        PackedInput::decode(&bytes),
        Some(PackedInput::MouseMove {
            modifiers: 0x05,
            x: 32768,
            y: 65535,
            seq: 0x0102_0304
        })
    );
}

#[test]
fn decode_mouse_down_and_up() {
    let down = [
        0x02, 0x08, 0x02, 0x00, 0x00, 0x00, 0x40, 0x2A, 0x00, 0x00, 0x00,
    ];
    assert_eq!(
        PackedInput::decode(&down),
        Some(PackedInput::MouseButton {
            down: true,
            modifiers: 0x08,
            button: 2,
            x: 0,
            y: 16384,
            seq: 42
        })
    );
    let up = [
        0x03, 0x00, 0x00, 0x34, 0x12, 0x78, 0x56, 0x2B, 0x00, 0x00, 0x00,
    ];
    assert_eq!(
        PackedInput::decode(&up),
        Some(PackedInput::MouseButton {
            down: false,
            modifiers: 0x00,
            button: 0,
            x: 0x1234,
            y: 0x5678,
            seq: 43
        })
    );
}

#[test]
fn decode_wheel_fractional_and_flags() {
    let pixel = make_wheel_frame(0x02, true, true, 0x8000, 0x4000, -12.5, 3.25);
    assert_eq!(pixel.len(), 15);
    assert_eq!(
        PackedInput::decode(&pixel),
        Some(PackedInput::Wheel {
            modifiers: 0x02,
            pixel_units: true,
            has_position: true,
            x: 0x8000,
            y: 0x4000,
            dx: -12.5,
            dy: 3.25
        })
    );
    let mut line = pixel.clone();
    line[2] = 0x00;
    assert_eq!(
        PackedInput::decode(&line),
        Some(PackedInput::Wheel {
            modifiers: 0x02,
            pixel_units: false,
            has_position: false,
            x: 0x8000,
            y: 0x4000,
            dx: -12.5,
            dy: 3.25
        })
    );
}

#[test]
fn decode_wheel_rejects_non_finite_floats() {
    assert_eq!(
        PackedInput::decode(&make_wheel_frame(0, true, true, 0, 0, f32::NAN, 0.0)),
        None
    );
    assert_eq!(
        PackedInput::decode(&make_wheel_frame(0, true, true, 0, 0, 0.0, f32::INFINITY)),
        None
    );
}

#[test]
fn decode_key_down_and_up() {
    let mut down = vec![0x05, 0x09, 0x01, 4];
    down.extend_from_slice(b"KeyA");
    assert_eq!(
        PackedInput::decode(&down),
        Some(PackedInput::Key {
            down: true,
            modifiers: 0x09,
            auto_repeat: true,
            code: "KeyA".into()
        })
    );
    let mut up = vec![0x06, 0x00, 0x00, 9];
    up.extend_from_slice(b"ShiftLeft");
    assert_eq!(
        PackedInput::decode(&up),
        Some(PackedInput::Key {
            down: false,
            modifiers: 0x00,
            auto_repeat: false,
            code: "ShiftLeft".into()
        })
    );
}

#[test]
fn decode_rejects_invalid_and_json_payloads() {
    let rejected: [&[u8]; 18] = [
        b"",
        br#"{"type":"pointer"}"#,
        b"request-keyframe",
        b"video-ready",
        &[0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0x01, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0x04, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0x04, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0x04, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &[0x05, 0, 0, 0],
        &[0x05, 0, 0, 4, 0x4B, 0x65],
        &[0x05, 0, 0, 2, 0x4B, 0x65, 0x79],
        &[0x05, 0, 0, 2, 0xFF, 0xFE],
        &[0x05, 0, 0],
        &[0x03; 10],
    ];
    for bytes in rejected {
        assert_eq!(PackedInput::decode(bytes), None, "{bytes:?}");
    }
}

#[test]
fn json_messages_decode_as_the_viewer_sends_them() {
    assert_eq!(
        parse_json(
            r#"{"type":"pointer","action":"down","x":0.25,"y":0.75,"button":0,"buttons":1,"clickCount":2,"modifiers":8}"#
        ),
        JsonInputMessage::Pointer {
            x: 0.25,
            y: 0.75,
            action: PointerAction::Down,
            buttons: 1,
            seq: 0,
            button: Some(0),
            click_run: Some(2),
            modifiers: 8
        }
    );
    assert_eq!(
        parse_json(r#"{"type":"magnify","phase":"change","x":0.5,"y":0.5,"amount":0.1}"#),
        JsonInputMessage::Magnify {
            x: 0.5,
            y: 0.5,
            amount: 0.1,
            phase: MagnifyPhase::Change
        }
    );
    assert_eq!(
        parse_json(r#"{"type":"text","text":"héllo"}"#),
        JsonInputMessage::Text {
            text: "héllo".into()
        }
    );
    assert_eq!(
        parse_json(r#"{"type":"key","action":"down","code":"KeyA","modifiers":0,"repeat":1}"#),
        JsonInputMessage::Key {
            code: "KeyA".into(),
            down: true,
            modifiers: 0,
            auto_repeat: true
        }
    );
    // Integers serve as doubles, and seq must be positive.
    assert_eq!(
        pointer_fields(&parse_json(
            r#"{"type":"pointer","action":"move","x":1,"y":0,"seq":-4}"#
        )),
        (1.0, 0.0, PointerAction::Move, 0, 0, None, None, 0)
    );
    assert_eq!(
        pointer_fields(&parse_json(
            r#"{"type":"pointer","action":"move","x":1,"y":0,"seq":4294967297}"#
        ))
        .4,
        1
    );
    assert_eq!(decode_json_input(br#"{"type":"sas"}"#), None);
    assert_eq!(
        decode_json_input(br#"{"type":"key","action":"press","code":"KeyA"}"#),
        None
    );
    assert_eq!(
        decode_json_input(br#"{"type":"wheel","x":0.5,"y":0.5,"dx":1}"#),
        None
    );
    assert_eq!(
        decode_json_input(br#"{"type":"pointer","action":"move","x":"0.5","y":0.5}"#),
        None
    );
    assert_eq!(decode_json_input(br#"[1]"#), None);
    assert_eq!(decode_input(br#" {"type":"text","text":"a"}"#), None);
    assert_eq!(
        decode_input(br#"{"type":"text","text":"a"}"#),
        Some(InputEvent::Json(JsonInputMessage::Text {
            text: "a".into()
        }))
    );
}

#[test]
fn data_channel_routing() {
    assert_eq!(
        classify_data_channel_message(b"video-ready"),
        DataChannelMessage::PictureReady
    );
    assert_eq!(
        classify_data_channel_message(b"request-keyframe"),
        DataChannelMessage::RequestKeyframe
    );
    assert_eq!(
        classify_data_channel_message(&[0x01]),
        DataChannelMessage::Input
    );
    assert_eq!(
        classify_data_channel_message(&[0x06, 1]),
        DataChannelMessage::Input
    );
    assert_eq!(
        classify_data_channel_message(b"{}"),
        DataChannelMessage::Input
    );
    assert_eq!(
        classify_data_channel_message(b""),
        DataChannelMessage::Input
    );
    assert_eq!(
        classify_data_channel_message(b"video-ready\n"),
        DataChannelMessage::Input
    );
}

#[test]
fn presses_keys_and_text_need_focus() {
    let focus = |data: &[u8]| decode_input(data).unwrap().needs_focus();
    assert!(focus(&[0x02, 0, 0, 0, 0x80, 0, 0x80, 0, 0, 0, 0]));
    assert!(!focus(&[0x03, 0, 0, 0, 0x80, 0, 0x80, 0, 0, 0, 0]));
    assert!(!focus(&[0x01, 0, 0, 0x80, 0, 0x80, 0, 0, 0, 0]));
    assert!(focus(&[0x05, 0, 0, 4, b'K', b'e', b'y', b'A']));
    assert!(!focus(&[0x06, 0, 0, 4, b'K', b'e', b'y', b'A']));
    assert!(!focus(&make_wheel_frame(0, true, true, 1, 1, 0.0, 3.0)));
    assert!(focus(
        br#"{"type":"pointer","action":"down","x":0.5,"y":0.5,"button":0}"#
    ));
    assert!(!focus(
        br#"{"type":"pointer","action":"up","x":0.5,"y":0.5,"button":0}"#
    ));
    assert!(!focus(
        br#"{"type":"pointer","action":"move","x":0.5,"y":0.5}"#
    ));
    assert!(focus(br#"{"type":"key","action":"down","code":"KeyA"}"#));
    assert!(!focus(br#"{"type":"key","action":"up","code":"KeyA"}"#));
    assert!(focus(br#"{"type":"text","text":"hi"}"#));
    assert!(!focus(
        br#"{"type":"magnify","x":0.5,"y":0.5,"amount":0.1,"phase":"begin"}"#
    ));
}
