//! Binary and JSON input decoding and dispatch. Events are created and inspected, never posted.

use std::sync::{Arc, Mutex};

use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventType};
use polter_input::*;

/// What a test needs from a posted event.
#[derive(Clone, Debug)]
struct Posted {
    ty: CGEventType,
    flags: CGEventFlags,
    location: CGPoint,
    keycode: i64,
    autorepeat: i64,
    click_state: i64,
    button_number: i64,
    scroll_axis1: i64,
}

type Log = Arc<Mutex<Vec<Posted>>>;

fn session(x: f64, y: f64, width: f64, height: f64) -> (PlatformInputSession, Log) {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let sink = log.clone();
    let session = PlatformInputSession::with_bounds(
        CGRect::new(CGPoint::new(x, y), CGSize::new(width, height)),
        Box::new(move |event: &CGEvent| {
            let e = Some(event);
            sink.lock().unwrap().push(Posted {
                ty: CGEvent::r#type(e),
                flags: CGEvent::flags(e),
                location: CGEvent::location(e),
                keycode: CGEvent::integer_value_field(e, CGEventField::KeyboardEventKeycode),
                autorepeat: CGEvent::integer_value_field(e, CGEventField::KeyboardEventAutorepeat),
                click_state: CGEvent::integer_value_field(e, CGEventField::MouseEventClickState),
                button_number: CGEvent::integer_value_field(
                    e,
                    CGEventField::MouseEventButtonNumber,
                ),
                scroll_axis1: CGEvent::integer_value_field(
                    e,
                    CGEventField::ScrollWheelEventPointDeltaAxis1,
                ),
            });
        }),
    );
    (session, log)
}

fn posted(log: &Log) -> Vec<Posted> {
    log.lock().unwrap().clone()
}

fn clear(log: &Log) {
    log.lock().unwrap().clear();
}

fn make_move_frame(mods: u8, x: u16, y: u16, seq: u32) -> Vec<u8> {
    let mut data = vec![0x01, mods];
    data.extend_from_slice(&x.to_le_bytes());
    data.extend_from_slice(&y.to_le_bytes());
    data.extend_from_slice(&seq.to_le_bytes());
    data
}

fn make_button_frame(down: bool, mods: u8, button: u8, x: u16, y: u16, seq: u32) -> Vec<u8> {
    let mut data = vec![if down { 0x02 } else { 0x03 }, mods, button];
    data.extend_from_slice(&x.to_le_bytes());
    data.extend_from_slice(&y.to_le_bytes());
    data.extend_from_slice(&seq.to_le_bytes());
    data
}

#[allow(clippy::too_many_arguments)]
fn make_wheel_frame(
    mods: u8,
    is_pixel: bool,
    has_coords: bool,
    x: u16,
    y: u16,
    dx: f32,
    dy: f32,
) -> Vec<u8> {
    let flags = u8::from(is_pixel) | (u8::from(has_coords) << 1);
    let mut data = vec![0x04, mods, flags];
    data.extend_from_slice(&x.to_le_bytes());
    data.extend_from_slice(&y.to_le_bytes());
    data.extend_from_slice(&dx.to_bits().to_le_bytes());
    data.extend_from_slice(&dy.to_bits().to_le_bytes());
    data
}

fn make_key_frame(down: bool, mods: u8, is_repeat: bool, code: &str) -> Vec<u8> {
    let mut data = vec![
        if down { 0x05 } else { 0x06 },
        mods,
        u8::from(is_repeat),
        code.len() as u8,
    ];
    data.extend_from_slice(code.as_bytes());
    data
}

fn assert_close(actual: f64, expected: f64, accuracy: f64) {
    assert!(
        (actual - expected).abs() <= accuracy,
        "{actual} is not within {accuracy} of {expected}"
    );
}

fn parse_json(text: &str) -> JsonInputMessage {
    decode_json_input(text.as_bytes()).unwrap()
}

#[test]
fn decode_mouse_move() {
    let bytes = [0x01, 0x05, 0x00, 0x80, 0xFF, 0xFF, 0x04, 0x03, 0x02, 0x01];
    assert_eq!(
        BinaryInputFrame::decode(&bytes),
        Some(BinaryInputFrame::MouseMove {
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
        BinaryInputFrame::decode(&down),
        Some(BinaryInputFrame::MouseButton {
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
        BinaryInputFrame::decode(&up),
        Some(BinaryInputFrame::MouseButton {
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
        BinaryInputFrame::decode(&pixel),
        Some(BinaryInputFrame::Wheel {
            modifiers: 0x02,
            is_pixel: true,
            has_coords: true,
            x: 0x8000,
            y: 0x4000,
            dx: -12.5,
            dy: 3.25
        })
    );
    let mut line = pixel.clone();
    line[2] = 0x00;
    assert_eq!(
        BinaryInputFrame::decode(&line),
        Some(BinaryInputFrame::Wheel {
            modifiers: 0x02,
            is_pixel: false,
            has_coords: false,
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
        BinaryInputFrame::decode(&make_wheel_frame(0, true, true, 0, 0, f32::NAN, 0.0)),
        None
    );
    assert_eq!(
        BinaryInputFrame::decode(&make_wheel_frame(0, true, true, 0, 0, 0.0, f32::INFINITY)),
        None
    );
}

#[test]
fn decode_key_down_and_up() {
    let mut down = vec![0x05, 0x09, 0x01, 4];
    down.extend_from_slice(b"KeyA");
    assert_eq!(
        BinaryInputFrame::decode(&down),
        Some(BinaryInputFrame::Key {
            down: true,
            modifiers: 0x09,
            is_repeat: true,
            code: "KeyA".into()
        })
    );
    let mut up = vec![0x06, 0x00, 0x00, 9];
    up.extend_from_slice(b"ShiftLeft");
    assert_eq!(
        BinaryInputFrame::decode(&up),
        Some(BinaryInputFrame::Key {
            down: false,
            modifiers: 0x00,
            is_repeat: false,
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
        assert_eq!(BinaryInputFrame::decode(bytes), None, "{bytes:?}");
    }
}

#[test]
fn stale_move_rejected_while_button_held() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    s.handle_direct(&make_button_frame(true, 0, 0, 0x8000, 0x8000, 11));
    assert_eq!(posted(&log).len(), 1);
    assert_eq!(posted(&log)[0].ty, CGEventType::LeftMouseDown);

    s.handle_direct(&make_move_frame(0, 0x1000, 0x1000, 10));
    assert_eq!(posted(&log).len(), 1);

    s.handle_direct(&make_move_frame(0, 0x2000, 0x2000, 11));
    assert_eq!(posted(&log).len(), 1);

    s.handle_direct(&make_move_frame(0, 0xC000, 0xC000, 12));
    let p = posted(&log);
    assert_eq!(p.len(), 2);
    assert_eq!(p[1].ty, CGEventType::LeftMouseDragged);
    assert_close(p[1].location.x, f64::from(0xC000) / 65535.0 * 1000.0, 0.5);
    assert_close(p[1].location.y, f64::from(0xC000) / 65535.0 * 1000.0, 0.5);
}

#[test]
fn pointer_seq_wraparound() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    s.handle_direct(&make_move_frame(0, 0x1000, 0x1000, 0xFFFF_FFFF));
    assert_eq!(posted(&log).len(), 1);
    s.handle_direct(&make_move_frame(0, 0x2000, 0x2000, 1));
    assert_eq!(posted(&log).len(), 2);
    s.handle_direct(&make_move_frame(0, 0x3000, 0x3000, 0xFFFF_FFFF));
    assert_eq!(posted(&log).len(), 2);
    s.handle_direct(&make_button_frame(true, 0, 0, 0x2000, 0x2000, 0xFFFF_FFFE));
    assert_eq!(posted(&log).len(), 3);
    assert_eq!(posted(&log)[2].ty, CGEventType::LeftMouseDown);
    s.handle_direct(&make_move_frame(0, 0x4000, 0x4000, 1));
    assert_eq!(posted(&log).len(), 3);
    s.handle_direct(&make_move_frame(0, 0x5000, 0x5000, 2));
    assert_eq!(posted(&log).len(), 4);
    assert_eq!(posted(&log)[3].ty, CGEventType::LeftMouseDragged);

    let (mut s2, log2) = session(0.0, 0.0, 1001.0, 1001.0);
    s2.handle_direct(&make_button_frame(true, 0, 0, 0x1000, 0x1000, 0xFFFF_FFFF));
    s2.handle_direct(&make_move_frame(0, 0x2000, 0x2000, 1));
    assert_eq!(posted(&log2).len(), 2);
    assert_eq!(posted(&log2)[1].ty, CGEventType::LeftMouseDragged);
}

#[test]
fn binary_wheel_applies_coordinates() {
    let (mut s, log) = session(100.0, 200.0, 1001.0, 501.0);
    s.handle_direct(&make_wheel_frame(
        0x01, true, true, 0x8000, 0x4000, -12.5, 3.25,
    ));
    let p = posted(&log);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].ty, CGEventType::ScrollWheel);
    let expected_x = 100.0 + f64::from(0x8000) / 65535.0 * 1000.0;
    let expected_y = 200.0 + f64::from(0x4000) / 65535.0 * 500.0;
    assert_close(p[0].location.x, expected_x, 0.5);
    assert_close(p[0].location.y, expected_y, 0.5);

    s.handle_direct(&make_wheel_frame(0x00, false, false, 0, 0, 0.0, 5.0));
    let p = posted(&log);
    assert_eq!(p.len(), 2);
    assert_eq!(p[1].ty, CGEventType::ScrollWheel);
    assert_close(p[1].location.x, expected_x, 0.5);
    assert_close(p[1].location.y, expected_y, 0.5);
}

#[test]
fn arrow_key_preserves_native_classification_flags_on_binary_and_json_paths() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    let arrows = [
        ("ArrowLeft", 0x7B),
        ("ArrowRight", 0x7C),
        ("ArrowDown", 0x7D),
        ("ArrowUp", 0x7E),
    ];
    let ctrl_arrow =
        CGEventFlags::MaskControl | CGEventFlags::MaskNumericPad | CGEventFlags::MaskSecondaryFn;
    for (code, key) in arrows {
        clear(&log);
        s.handle_direct(&make_key_frame(true, 0x02, false, code));
        s.handle_direct(&make_key_frame(false, 0x02, false, code));
        let p = posted(&log);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].ty, CGEventType::KeyDown);
        assert_eq!(p[1].ty, CGEventType::KeyUp);
        assert_eq!(p[0].keycode, key);
        assert_eq!(p[1].keycode, key);
        assert_eq!(p[0].flags, ctrl_arrow);
        assert_eq!(p[1].flags, ctrl_arrow);

        clear(&log);
        s.handle_direct(
            format!(r#"{{"type":"key","action":"down","code":"{code}","modifiers":2}}"#).as_bytes(),
        );
        s.handle_direct(
            format!(r#"{{"type":"key","action":"up","code":"{code}","modifiers":2}}"#).as_bytes(),
        );
        let p = posted(&log);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].ty, CGEventType::KeyDown);
        assert_eq!(p[1].ty, CGEventType::KeyUp);
        assert_eq!(p[0].keycode, key);
        assert_eq!(p[1].keycode, key);
        assert_eq!(p[0].flags, ctrl_arrow);
        assert_eq!(p[1].flags, ctrl_arrow);
    }

    clear(&log);
    s.handle_direct(&make_key_frame(true, 0x00, false, "ArrowLeft"));
    s.handle_direct(&make_key_frame(true, 0x03, false, "ArrowRight"));
    let p = posted(&log);
    assert_eq!(p.len(), 2);
    assert_eq!(
        p[0].flags,
        CGEventFlags::MaskNumericPad | CGEventFlags::MaskSecondaryFn
    );
    assert_eq!(
        p[1].flags,
        CGEventFlags::MaskShift
            | CGEventFlags::MaskControl
            | CGEventFlags::MaskNumericPad
            | CGEventFlags::MaskSecondaryFn
    );
}

#[test]
fn key_classification_ordinary_modifiers_and_untrusted_bits() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    s.handle_direct(&make_key_frame(true, 0x00, false, "KeyA"));
    s.handle_direct(&make_key_frame(true, 0x02, false, "KeyA"));
    s.handle_direct(&make_key_frame(true, 0x00, false, "F11"));
    s.handle_direct(&make_key_frame(true, 0x00, false, "Numpad0"));
    s.handle_direct(&make_key_frame(true, 0x00, false, "Insert"));
    s.handle_direct(&make_key_frame(true, 0xE0, false, "KeyA"));
    s.handle_direct(br#"{"type":"key","action":"down","code":"KeyA","modifiers":8388608}"#);
    let p = posted(&log);
    assert_eq!(p.len(), 7);
    assert_eq!(p[0].flags, CGEventFlags::empty());
    assert_eq!(p[1].flags, CGEventFlags::MaskControl);
    assert_eq!(p[2].flags, CGEventFlags::MaskSecondaryFn);
    assert_eq!(p[3].flags, CGEventFlags::MaskNumericPad);
    assert_eq!(
        p[4].flags,
        CGEventFlags::MaskHelp | CGEventFlags::MaskSecondaryFn
    );
    assert_eq!(p[5].flags, CGEventFlags::empty());
    assert_eq!(p[6].flags, CGEventFlags::empty());

    clear(&log);
    s.handle_direct(&make_key_frame(true, 0x02, false, "ControlLeft"));
    s.handle_direct(&make_key_frame(false, 0x00, false, "ControlLeft"));
    s.handle_direct(&make_key_frame(true, 0x00, false, "Fn"));
    s.handle_direct(&make_key_frame(false, 0x00, false, "Fn"));
    let p = posted(&log);
    assert_eq!(p.len(), 4);
    assert_eq!(p[0].ty, CGEventType::FlagsChanged);
    assert_eq!(p[0].flags, CGEventFlags::MaskControl);
    assert_eq!(p[1].ty, CGEventType::FlagsChanged);
    assert_eq!(p[1].flags, CGEventFlags::empty());
    assert_eq!(p[2].ty, CGEventType::FlagsChanged);
    assert_eq!(p[2].flags, CGEventFlags::MaskSecondaryFn);
    assert_eq!(p[3].ty, CGEventType::FlagsChanged);
    assert_eq!(p[3].flags, CGEventFlags::empty());
}

/// Builds a forward line for display 1 and splits it into the decoded JSON payload message,
/// its JSON text and the binary payload.
fn parse_dual_envelope(
    frame: &[u8],
    state: &mut PointerSessionState,
) -> (JsonInputMessage, Vec<u8>, Vec<u8>) {
    let line = build_forward_line("s1", 1, frame, state, system_uptime()).unwrap();
    assert!(line.ends_with('\n'));
    let body = line.trim_end_matches('\n');
    let binary = match parse_request_line(body.as_bytes()).unwrap() {
        DaemonRequest::Input { payload, .. } => payload,
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(binary, frame);
    let start = body.find(r#""payload":"#).unwrap() + r#""payload":"#.len();
    let json_payload = body.as_bytes()[start..body.len() - 1].to_vec();
    let message = decode_json_input(&json_payload).unwrap();
    (message, json_payload, binary)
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
            click_count,
            modifiers,
        } => (x, y, action, buttons, seq, button, click_count, modifiers),
        ref other => panic!("not a pointer message: {other:?}"),
    }
}

fn frame_json(frame: &[u8], state: &mut PointerSessionState, now: f64) -> Option<String> {
    binary_frame_to_json(
        frame,
        state,
        CGRect::new(CGPoint::ZERO, CGSize::new(1920.0, 1080.0)),
        now,
    )
}

#[test]
fn binary_frame_to_json_all_opcodes_and_session_round_trip() {
    let (mut json_session, json_log) = session(10.0, 20.0, 1001.0, 501.0);
    let (mut binary_session, binary_log) = session(10.0, 20.0, 1001.0, 501.0);
    let mut state = PointerSessionState::default();

    // Coordinate-free wheel before any pointer event resolves the cursor into the bounds.
    let initial_wheel = make_wheel_frame(0x00, false, false, 0, 0, 0.0, 5.0);
    let (obj, json_payload, binary) = parse_dual_envelope(&initial_wheel, &mut state);
    match obj {
        JsonInputMessage::Wheel { x, y, dy, .. } => {
            assert!((0.0..=1.0).contains(&x));
            assert!((0.0..=1.0).contains(&y));
            assert_close(dy, 50.0, 1e-6);
        }
        other => panic!("{other:?}"),
    }
    json_session.handle_direct(&json_payload);
    binary_session.handle_direct(&binary);
    assert_eq!(
        posted(&json_log).last().unwrap().ty,
        CGEventType::ScrollWheel
    );
    assert_eq!(
        posted(&binary_log).last().unwrap().ty,
        CGEventType::ScrollWheel
    );
    assert_eq!(posted(&json_log).last().unwrap().scroll_axis1, -50);

    // 0x01: mouse move, no buttons held.
    clear(&json_log);
    clear(&binary_log);
    let move_frame = make_move_frame(0x05, 0x8000, 0x4000, 101);
    let (obj, json_payload, binary) = parse_dual_envelope(&move_frame, &mut state);
    let (x, y, action, buttons, seq, _, _, modifiers) = pointer_fields(&obj);
    assert_eq!(action, PointerAction::Move);
    assert_eq!(buttons, 0);
    assert_close(x, f64::from(0x8000) / 65535.0, 1e-6);
    assert_close(y, f64::from(0x4000) / 65535.0, 1e-6);
    assert_eq!(modifiers, 0x05);
    assert_eq!(seq, 101);
    let json_text = String::from_utf8(json_payload.clone()).unwrap();
    assert!(json_text.contains(r#""type":"pointer""#));
    json_session.handle_direct(&json_payload);
    binary_session.handle_direct(&binary);
    let lp = posted(&json_log);
    assert_eq!(lp.len(), 1);
    assert_eq!(lp[0].ty, CGEventType::MouseMoved);
    assert_close(
        lp[0].location.x,
        10.0 + f64::from(0x8000) / 65535.0 * 1000.0,
        0.5,
    );
    assert_close(
        lp[0].location.y,
        20.0 + f64::from(0x4000) / 65535.0 * 500.0,
        0.5,
    );
    assert_eq!(
        lp[0].flags,
        CGEventFlags::MaskShift | CGEventFlags::MaskAlternate
    );
    let bp = posted(&binary_log);
    assert_eq!(bp.len(), 1);
    assert_eq!(bp[0].ty, CGEventType::MouseMoved);

    // 0x02 left down, 0x01 drag keeps buttons=1, 0x03 left up clears.
    clear(&json_log);
    clear(&binary_log);
    let (obj, json_payload, binary) = parse_dual_envelope(
        &make_button_frame(true, 0x08, 0, 0x4000, 0xC000, 102),
        &mut state,
    );
    let (_, _, action, _, _, button, _, _) = pointer_fields(&obj);
    assert_eq!(action, PointerAction::Down);
    assert_eq!(button, Some(0));
    json_session.handle_direct(&json_payload);
    binary_session.handle_direct(&binary);
    assert_eq!(
        posted(&json_log).last().unwrap().ty,
        CGEventType::LeftMouseDown
    );
    assert_eq!(
        posted(&binary_log).last().unwrap().ty,
        CGEventType::LeftMouseDown
    );

    let (obj, json_payload, binary) =
        parse_dual_envelope(&make_move_frame(0x00, 0x6000, 0xC000, 103), &mut state);
    assert_eq!(pointer_fields(&obj).3, 1);
    json_session.handle_direct(&json_payload);
    binary_session.handle_direct(&binary);
    assert_eq!(
        posted(&json_log).last().unwrap().ty,
        CGEventType::LeftMouseDragged
    );
    assert_eq!(
        posted(&binary_log).last().unwrap().ty,
        CGEventType::LeftMouseDragged
    );

    let (obj, json_payload, binary) = parse_dual_envelope(
        &make_button_frame(false, 0x00, 0, 0x6000, 0xC000, 104),
        &mut state,
    );
    let (_, _, action, _, _, button, click_count, _) = pointer_fields(&obj);
    assert_eq!(action, PointerAction::Up);
    assert_eq!(button, Some(0));
    assert_eq!(click_count, Some(1));
    json_session.handle_direct(&json_payload);
    binary_session.handle_direct(&binary);
    assert_eq!(
        posted(&json_log).last().unwrap().ty,
        CGEventType::LeftMouseUp
    );
    assert_eq!(
        posted(&binary_log).last().unwrap().ty,
        CGEventType::LeftMouseUp
    );

    // Multi-click: a quick second press at the same point counts 2 on down and up.
    let mut click_state = PointerSessionState::default();
    let c1_down = frame_json(
        &make_button_frame(true, 0, 0, 0x5000, 0x5000, 200),
        &mut click_state,
        10.0,
    )
    .unwrap();
    assert_eq!(pointer_fields(&parse_json(&c1_down)).6, Some(1));
    frame_json(
        &make_button_frame(false, 0, 0, 0x5000, 0x5000, 201),
        &mut click_state,
        10.05,
    )
    .unwrap();
    let c2_down = frame_json(
        &make_button_frame(true, 0, 0, 0x5010, 0x5010, 202),
        &mut click_state,
        10.20,
    )
    .unwrap();
    assert_eq!(pointer_fields(&parse_json(&c2_down)).6, Some(2));
    let c2_up = frame_json(
        &make_button_frame(false, 0, 0, 0x5010, 0x5010, 203),
        &mut click_state,
        10.25,
    )
    .unwrap();
    assert_eq!(pointer_fields(&parse_json(&c2_up)).6, Some(2));
    let (mut click_session, click_log) = session(10.0, 20.0, 1001.0, 501.0);
    click_session.handle_direct(c2_down.as_bytes());
    assert_eq!(posted(&click_log).last().unwrap().click_state, 2);

    // Right (button 2, mask 2) and middle (button 1, mask 4) drags.
    parse_dual_envelope(
        &make_button_frame(true, 0, 2, 0x2000, 0x2000, 105),
        &mut state,
    );
    let (obj, json_payload, _) =
        parse_dual_envelope(&make_move_frame(0, 0x3000, 0x2000, 106), &mut state);
    assert_eq!(pointer_fields(&obj).3, 2);
    json_session.handle_direct(&json_payload);
    assert_eq!(
        posted(&json_log).last().unwrap().ty,
        CGEventType::RightMouseDragged
    );
    parse_dual_envelope(
        &make_button_frame(false, 0, 2, 0x3000, 0x2000, 107),
        &mut state,
    );

    parse_dual_envelope(
        &make_button_frame(true, 0, 1, 0x5000, 0x5000, 108),
        &mut state,
    );
    let (obj, json_payload, _) =
        parse_dual_envelope(&make_move_frame(0, 0x5000, 0x6000, 109), &mut state);
    assert_eq!(pointer_fields(&obj).3, 4);
    json_session.handle_direct(&json_payload);
    assert_eq!(
        posted(&json_log).last().unwrap().ty,
        CGEventType::OtherMouseDragged
    );
    parse_dual_envelope(
        &make_button_frame(false, 0, 1, 0x5000, 0x6000, 110),
        &mut state,
    );

    // 0x04: wheel with coordinates sets the last point; a coordinate-free wheel reuses it.
    clear(&json_log);
    clear(&binary_log);
    let wheel = make_wheel_frame(0x02, true, true, 0x8000, 0x4000, -12.5, 3.25);
    let (obj, json_payload, binary) = parse_dual_envelope(&wheel, &mut state);
    match obj {
        JsonInputMessage::Wheel {
            x,
            y,
            dx,
            dy,
            modifiers,
        } => {
            assert_close(x, f64::from(0x8000) / 65535.0, 1e-6);
            assert_close(y, f64::from(0x4000) / 65535.0, 1e-6);
            assert_close(dx, -12.5, 1e-5);
            assert_close(dy, 3.25, 1e-5);
            assert_eq!(modifiers, 0x02);
        }
        other => panic!("{other:?}"),
    }
    json_session.handle_direct(&json_payload);
    binary_session.handle_direct(&binary);
    let lp = posted(&json_log);
    assert_eq!(lp.len(), 1);
    assert_eq!(lp[0].ty, CGEventType::ScrollWheel);
    assert_eq!(lp[0].flags, CGEventFlags::MaskControl);
    let bp = posted(&binary_log);
    assert_eq!(bp.len(), 1);
    assert_eq!(bp[0].ty, CGEventType::ScrollWheel);

    let no_coords = make_wheel_frame(0x00, false, false, 0, 0, 0.0, 5.0);
    let (obj, json_payload, binary) = parse_dual_envelope(&no_coords, &mut state);
    match obj {
        JsonInputMessage::Wheel { x, y, .. } => {
            assert_close(x, f64::from(0x8000) / 65535.0, 1e-6);
            assert_close(y, f64::from(0x4000) / 65535.0, 1e-6);
        }
        other => panic!("{other:?}"),
    }
    json_session.handle_direct(&json_payload);
    binary_session.handle_direct(&binary);
    assert_eq!(posted(&json_log).len(), 2);
    assert_eq!(posted(&binary_log).len(), 2);

    // 0x05: key down with repeat.
    clear(&json_log);
    clear(&binary_log);
    let (obj, json_payload, binary) =
        parse_dual_envelope(&make_key_frame(true, 0x09, true, "KeyA"), &mut state);
    assert_eq!(
        obj,
        JsonInputMessage::Key {
            code: "KeyA".into(),
            down: true,
            modifiers: 0x09,
            is_repeat: true
        }
    );
    assert!(String::from_utf8(json_payload.clone())
        .unwrap()
        .contains(r#""repeat":true"#));
    json_session.handle_direct(&json_payload);
    binary_session.handle_direct(&binary);
    let lp = posted(&json_log);
    assert_eq!(lp.len(), 1);
    assert_eq!(lp[0].ty, CGEventType::KeyDown);
    assert_eq!(lp[0].keycode, 0x00);
    assert_eq!(lp[0].autorepeat, 1);
    assert_eq!(
        lp[0].flags,
        CGEventFlags::MaskShift | CGEventFlags::MaskCommand
    );
    let bp = posted(&binary_log);
    assert_eq!(bp.len(), 1);
    assert_eq!(bp[0].ty, CGEventType::KeyDown);

    // 0x06: key up.
    clear(&json_log);
    clear(&binary_log);
    let (obj, json_payload, binary) =
        parse_dual_envelope(&make_key_frame(false, 0x00, false, "Enter"), &mut state);
    assert_eq!(
        obj,
        JsonInputMessage::Key {
            code: "Enter".into(),
            down: false,
            modifiers: 0,
            is_repeat: false
        }
    );
    assert!(String::from_utf8(json_payload.clone())
        .unwrap()
        .contains(r#""repeat":false"#));
    json_session.handle_direct(&json_payload);
    binary_session.handle_direct(&binary);
    let lp = posted(&json_log);
    assert_eq!(lp.len(), 1);
    assert_eq!(lp[0].ty, CGEventType::KeyUp);
    assert_eq!(lp[0].keycode, 0x24);
    let bp = posted(&binary_log);
    assert_eq!(bp.len(), 1);
    assert_eq!(bp[0].ty, CGEventType::KeyUp);

    // Unknown or invalid frames have no JSON form and travel as payloadB64 only.
    let mut unused = PointerSessionState::default();
    assert_eq!(frame_json(&[], &mut unused, 0.0), None);
    assert_eq!(frame_json(&[0x07, 0, 0, 0, 0], &mut unused, 0.0), None);
    assert_eq!(frame_json(&[0x01, 0, 0], &mut unused, 0.0), None);
    let unknown = [0x07, 0x01, 0x02];
    let fallback = build_forward_line("s1", 1, &unknown, &mut unused, 0.0).unwrap();
    assert_eq!(
        fallback,
        "{\"session\":\"s1\",\"display\":1,\"payloadB64\":\"BwEC\"}\n"
    );
}

#[test]
fn side_mouse_buttons_binary_json_drag_release_and_privileged_mask() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    for button in [3u8, 4] {
        clear(&log);
        s.handle_direct(&make_button_frame(true, 0, button, 0x8000, 0x8000, 0));
        s.handle_direct(&make_move_frame(0, 0x9000, 0x9000, 0));
        s.handle_direct(&make_button_frame(false, 0, button, 0x9000, 0x9000, 0));
        let p = posted(&log);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].ty, CGEventType::OtherMouseDown);
        assert_eq!(p[0].button_number, i64::from(button));
        assert_eq!(p[1].ty, CGEventType::OtherMouseDragged);
        assert_eq!(p[1].button_number, i64::from(button));
        assert_eq!(p[2].ty, CGEventType::OtherMouseUp);
        assert_eq!(p[2].button_number, i64::from(button));
    }

    for (button, mask) in [(3, 8), (4, 16)] {
        clear(&log);
        s.handle_direct(
            format!(r#"{{"type":"pointer","action":"down","x":0.5,"y":0.5,"button":{button},"buttons":{mask}}}"#)
                .as_bytes(),
        );
        s.handle_direct(
            format!(r#"{{"type":"pointer","action":"move","x":0.6,"y":0.6,"buttons":{mask}}}"#)
                .as_bytes(),
        );
        s.handle_direct(
            format!(r#"{{"type":"pointer","action":"up","x":0.6,"y":0.6,"button":{button},"buttons":0}}"#)
                .as_bytes(),
        );
        let p = posted(&log);
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].ty, CGEventType::OtherMouseDown);
        assert_eq!(p[0].button_number, button);
        assert_eq!(p[1].ty, CGEventType::OtherMouseDragged);
        assert_eq!(p[1].button_number, button);
        assert_eq!(p[2].ty, CGEventType::OtherMouseUp);
        assert_eq!(p[2].button_number, button);
    }

    clear(&log);
    s.handle_direct(&make_button_frame(true, 0, 5, 0x8000, 0x8000, 0));
    s.handle_direct(br#"{"type":"pointer","action":"down","x":0.5,"y":0.5,"button":5}"#);
    assert!(posted(&log).is_empty());

    s.handle_direct(&make_button_frame(true, 0, 3, 0x8000, 0x8000, 0));
    s.handle_direct(&make_button_frame(true, 0, 4, 0x8000, 0x8000, 0));
    clear(&log);
    s.release_held();
    let p = posted(&log);
    assert_eq!(p.len(), 2);
    assert_eq!(p[0].ty, CGEventType::OtherMouseUp);
    assert_eq!(p[0].button_number, 3);
    assert_eq!(p[1].ty, CGEventType::OtherMouseUp);
    assert_eq!(p[1].button_number, 4);

    let mut state = PointerSessionState::default();
    for (button, mask) in [(3u8, 8), (4u8, 16)] {
        let down = frame_json(
            &make_button_frame(true, 0, button, 0x8000, 0x8000, 0),
            &mut state,
            system_uptime(),
        )
        .unwrap();
        assert_eq!(
            pointer_fields(&parse_json(&down)).5,
            Some(i64::from(button))
        );
        assert_eq!(state.buttons, mask);
        let mv = frame_json(
            &make_move_frame(0, 0x9000, 0x9000, 0),
            &mut state,
            system_uptime(),
        )
        .unwrap();
        assert_eq!(pointer_fields(&parse_json(&mv)).3, mask);
        let up = frame_json(
            &make_button_frame(false, 0, button, 0x9000, 0x9000, 0),
            &mut state,
            system_uptime(),
        )
        .unwrap();
        assert_eq!(pointer_fields(&parse_json(&up)).5, Some(i64::from(button)));
        assert_eq!(state.buttons, 0);
    }
}

// JSON messages, routing and classification tables.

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
            click_count: Some(2),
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
            is_repeat: true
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
fn json_pointer_seq_rules() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    s.handle_direct(br#"{"type":"pointer","action":"move","x":0.1,"y":0.1,"seq":5}"#);
    s.handle_direct(br#"{"type":"pointer","action":"move","x":0.2,"y":0.2,"seq":5}"#);
    assert_eq!(posted(&log).len(), 1);
    // An older press still runs, without moving the sequence back.
    s.handle_direct(br#"{"type":"pointer","action":"down","x":0.2,"y":0.2,"seq":3,"button":0}"#);
    assert_eq!(posted(&log).len(), 2);
    assert_eq!(posted(&log)[1].click_state, 1);
    s.handle_direct(br#"{"type":"pointer","action":"move","x":0.3,"y":0.3,"seq":4,"buttons":1}"#);
    assert_eq!(posted(&log).len(), 2);
    s.handle_direct(br#"{"type":"pointer","action":"move","x":0.3,"y":0.3,"seq":6,"buttons":1}"#);
    assert_eq!(posted(&log).len(), 3);
    assert_eq!(posted(&log)[2].ty, CGEventType::LeftMouseDragged);
    // An unknown action is dropped.
    s.handle_direct(br#"{"type":"pointer","action":"hover","x":0.3,"y":0.3,"button":0}"#);
    assert_eq!(posted(&log).len(), 3);
}

#[test]
fn empty_bounds_drop_pointer_input() {
    let (mut s, log) = session(0.0, 0.0, 0.0, 0.0);
    s.handle_direct(&make_move_frame(0, 1, 1, 1));
    s.handle_direct(&make_button_frame(true, 0, 0, 1, 1, 2));
    s.handle_direct(&make_wheel_frame(0, true, true, 1, 1, 1.0, 1.0));
    s.handle_direct(br#"{"type":"wheel","x":0.5,"y":0.5,"dx":1,"dy":1}"#);
    assert!(posted(&log).is_empty());
    // Keys need no coordinates.
    s.handle_direct(&make_key_frame(true, 0, false, "KeyB"));
    s.handle_direct(&make_key_frame(false, 0, false, "KeyB"));
    assert_eq!(posted(&log).len(), 2);
    s.handle_direct(&make_key_frame(true, 0, false, "NoSuchKey"));
    assert_eq!(posted(&log).len(), 2);
}

#[test]
fn json_wheel_and_binary_multi_click() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    s.handle_direct(br#"{"type":"wheel","x":0.5,"y":0.5,"dx":-2.5,"dy":40,"modifiers":4}"#);
    let p = posted(&log);
    assert_eq!(p[0].ty, CGEventType::ScrollWheel);
    assert_eq!(p[0].scroll_axis1, -40);
    assert_eq!(p[0].flags, CGEventFlags::MaskAlternate);
    assert_close(p[0].location.x, 500.0, 1e-9);

    clear(&log);
    for _ in 0..4 {
        s.handle_direct(&make_button_frame(true, 0, 0, 0x8000, 0x8000, 0));
        s.handle_direct(&make_button_frame(false, 0, 0, 0x8000, 0x8000, 0));
    }
    let counts: Vec<i64> = posted(&log).iter().map(|p| p.click_state).collect();
    assert_eq!(counts, vec![1, 1, 2, 2, 3, 3, 3, 3]);
    clear(&log);
    s.handle_direct(&make_button_frame(true, 0, 2, 0x8000, 0x8000, 0));
    assert_eq!(posted(&log)[0].click_state, 1);
    assert_eq!(posted(&log)[0].ty, CGEventType::RightMouseDown);
}

#[test]
fn composed_character_split() {
    assert_eq!(composed_characters(""), Vec::<Vec<u16>>::new());
    assert_eq!(composed_characters("ab"), vec![vec![0x61], vec![0x62]]);
    assert_eq!(
        composed_characters("e\u{301}x"),
        vec![vec![0x65, 0x301], vec![0x78]]
    );
    assert_eq!(composed_characters("😀"), vec![vec![0xD83D, 0xDE00]]);
}

#[test]
fn key_classification_table() {
    assert_eq!(key_classification(0x00), CGEventFlags::empty());
    assert_eq!(
        key_classification(0x7B),
        CGEventFlags::MaskNumericPad | CGEventFlags::MaskSecondaryFn
    );
    assert_eq!(key_classification(0x52), CGEventFlags::MaskNumericPad);
    assert_eq!(key_classification(0x67), CGEventFlags::MaskSecondaryFn);
    // Modifier keys are not classified.
    assert_eq!(key_classification(0x3F), CGEventFlags::empty());
}
