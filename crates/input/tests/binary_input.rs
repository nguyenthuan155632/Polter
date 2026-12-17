//! Binary and JSON input decoding and dispatch. Events are created and inspected, never posted.
#![cfg(target_os = "macos")]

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

fn make_key_frame(down: bool, mods: u8, auto_repeat: bool, code: &str) -> Vec<u8> {
    let mut data = vec![
        if down { 0x05 } else { 0x06 },
        mods,
        u8::from(auto_repeat),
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
fn stale_move_rejected_while_button_held() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    s.apply_locally(&make_button_frame(true, 0, 0, 0x8000, 0x8000, 11));
    assert_eq!(posted(&log).len(), 1);
    assert_eq!(posted(&log)[0].ty, CGEventType::LeftMouseDown);

    s.apply_locally(&make_move_frame(0, 0x1000, 0x1000, 10));
    assert_eq!(posted(&log).len(), 1);

    s.apply_locally(&make_move_frame(0, 0x2000, 0x2000, 11));
    assert_eq!(posted(&log).len(), 1);

    s.apply_locally(&make_move_frame(0, 0xC000, 0xC000, 12));
    let p = posted(&log);
    assert_eq!(p.len(), 2);
    assert_eq!(p[1].ty, CGEventType::LeftMouseDragged);
    assert_close(p[1].location.x, f64::from(0xC000) / 65535.0 * 1000.0, 0.5);
    assert_close(p[1].location.y, f64::from(0xC000) / 65535.0 * 1000.0, 0.5);
}

#[test]
fn pointer_seq_wraparound() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    s.apply_locally(&make_move_frame(0, 0x1000, 0x1000, 0xFFFF_FFFF));
    assert_eq!(posted(&log).len(), 1);
    s.apply_locally(&make_move_frame(0, 0x2000, 0x2000, 1));
    assert_eq!(posted(&log).len(), 2);
    s.apply_locally(&make_move_frame(0, 0x3000, 0x3000, 0xFFFF_FFFF));
    assert_eq!(posted(&log).len(), 2);
    s.apply_locally(&make_button_frame(true, 0, 0, 0x2000, 0x2000, 0xFFFF_FFFE));
    assert_eq!(posted(&log).len(), 3);
    assert_eq!(posted(&log)[2].ty, CGEventType::LeftMouseDown);
    s.apply_locally(&make_move_frame(0, 0x4000, 0x4000, 1));
    assert_eq!(posted(&log).len(), 3);
    s.apply_locally(&make_move_frame(0, 0x5000, 0x5000, 2));
    assert_eq!(posted(&log).len(), 4);
    assert_eq!(posted(&log)[3].ty, CGEventType::LeftMouseDragged);

    let (mut s2, log2) = session(0.0, 0.0, 1001.0, 1001.0);
    s2.apply_locally(&make_button_frame(true, 0, 0, 0x1000, 0x1000, 0xFFFF_FFFF));
    s2.apply_locally(&make_move_frame(0, 0x2000, 0x2000, 1));
    assert_eq!(posted(&log2).len(), 2);
    assert_eq!(posted(&log2)[1].ty, CGEventType::LeftMouseDragged);
}

#[test]
fn binary_wheel_applies_coordinates() {
    let (mut s, log) = session(100.0, 200.0, 1001.0, 501.0);
    s.apply_locally(&make_wheel_frame(
        0x01, true, true, 0x8000, 0x4000, -12.5, 3.25,
    ));
    let p = posted(&log);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].ty, CGEventType::ScrollWheel);
    let expected_x = 100.0 + f64::from(0x8000) / 65535.0 * 1000.0;
    let expected_y = 200.0 + f64::from(0x4000) / 65535.0 * 500.0;
    assert_close(p[0].location.x, expected_x, 0.5);
    assert_close(p[0].location.y, expected_y, 0.5);

    s.apply_locally(&make_wheel_frame(0x00, false, false, 0, 0, 0.0, 5.0));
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
        s.apply_locally(&make_key_frame(true, 0x02, false, code));
        s.apply_locally(&make_key_frame(false, 0x02, false, code));
        let p = posted(&log);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].ty, CGEventType::KeyDown);
        assert_eq!(p[1].ty, CGEventType::KeyUp);
        assert_eq!(p[0].keycode, key);
        assert_eq!(p[1].keycode, key);
        assert_eq!(p[0].flags, ctrl_arrow);
        assert_eq!(p[1].flags, ctrl_arrow);

        clear(&log);
        s.apply_locally(
            format!(r#"{{"type":"key","action":"down","code":"{code}","modifiers":2}}"#).as_bytes(),
        );
        s.apply_locally(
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
    s.apply_locally(&make_key_frame(true, 0x00, false, "ArrowLeft"));
    s.apply_locally(&make_key_frame(true, 0x03, false, "ArrowRight"));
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
    s.apply_locally(&make_key_frame(true, 0x00, false, "KeyA"));
    s.apply_locally(&make_key_frame(true, 0x02, false, "KeyA"));
    s.apply_locally(&make_key_frame(true, 0x00, false, "F11"));
    s.apply_locally(&make_key_frame(true, 0x00, false, "Numpad0"));
    s.apply_locally(&make_key_frame(true, 0x00, false, "Insert"));
    s.apply_locally(&make_key_frame(true, 0xE0, false, "KeyA"));
    s.apply_locally(br#"{"type":"key","action":"down","code":"KeyA","modifiers":8388608}"#);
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
    s.apply_locally(&make_key_frame(true, 0x02, false, "ControlLeft"));
    s.apply_locally(&make_key_frame(false, 0x00, false, "ControlLeft"));
    s.apply_locally(&make_key_frame(true, 0x00, false, "Fn"));
    s.apply_locally(&make_key_frame(false, 0x00, false, "Fn"));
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
    state: &mut PointerTrack,
) -> (JsonInputMessage, Vec<u8>, Vec<u8>) {
    let line = relay_line("s1", 1, frame, state, uptime_seconds()).unwrap();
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
            click_run,
            modifiers,
        } => (x, y, action, buttons, seq, button, click_run, modifiers),
        ref other => panic!("not a pointer message: {other:?}"),
    }
}

fn frame_json(frame: &[u8], state: &mut PointerTrack, now: f64) -> Option<String> {
    frame_as_json(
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
    let mut state = PointerTrack::default();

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
    json_session.apply_locally(&json_payload);
    binary_session.apply_locally(&binary);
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
    json_session.apply_locally(&json_payload);
    binary_session.apply_locally(&binary);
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
    json_session.apply_locally(&json_payload);
    binary_session.apply_locally(&binary);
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
    json_session.apply_locally(&json_payload);
    binary_session.apply_locally(&binary);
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
    let (_, _, action, _, _, button, click_run, _) = pointer_fields(&obj);
    assert_eq!(action, PointerAction::Up);
    assert_eq!(button, Some(0));
    assert_eq!(click_run, Some(1));
    json_session.apply_locally(&json_payload);
    binary_session.apply_locally(&binary);
    assert_eq!(
        posted(&json_log).last().unwrap().ty,
        CGEventType::LeftMouseUp
    );
    assert_eq!(
        posted(&binary_log).last().unwrap().ty,
        CGEventType::LeftMouseUp
    );

    // Multi-click: a quick second press at the same point counts 2 on down and up.
    let mut click_state = PointerTrack::default();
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
    click_session.apply_locally(c2_down.as_bytes());
    assert_eq!(posted(&click_log).last().unwrap().click_state, 2);

    // Right (button 2, mask 2) and middle (button 1, mask 4) drags.
    parse_dual_envelope(
        &make_button_frame(true, 0, 2, 0x2000, 0x2000, 105),
        &mut state,
    );
    let (obj, json_payload, _) =
        parse_dual_envelope(&make_move_frame(0, 0x3000, 0x2000, 106), &mut state);
    assert_eq!(pointer_fields(&obj).3, 2);
    json_session.apply_locally(&json_payload);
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
    json_session.apply_locally(&json_payload);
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
    json_session.apply_locally(&json_payload);
    binary_session.apply_locally(&binary);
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
    json_session.apply_locally(&json_payload);
    binary_session.apply_locally(&binary);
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
            auto_repeat: true
        }
    );
    assert!(String::from_utf8(json_payload.clone())
        .unwrap()
        .contains(r#""repeat":true"#));
    json_session.apply_locally(&json_payload);
    binary_session.apply_locally(&binary);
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
            auto_repeat: false
        }
    );
    assert!(String::from_utf8(json_payload.clone())
        .unwrap()
        .contains(r#""repeat":false"#));
    json_session.apply_locally(&json_payload);
    binary_session.apply_locally(&binary);
    let lp = posted(&json_log);
    assert_eq!(lp.len(), 1);
    assert_eq!(lp[0].ty, CGEventType::KeyUp);
    assert_eq!(lp[0].keycode, 0x24);
    let bp = posted(&binary_log);
    assert_eq!(bp.len(), 1);
    assert_eq!(bp[0].ty, CGEventType::KeyUp);

    // Unknown or invalid frames have no JSON form and travel as payloadB64 only.
    let mut unused = PointerTrack::default();
    assert_eq!(frame_json(&[], &mut unused, 0.0), None);
    assert_eq!(frame_json(&[0x07, 0, 0, 0, 0], &mut unused, 0.0), None);
    assert_eq!(frame_json(&[0x01, 0, 0], &mut unused, 0.0), None);
    let unknown = [0x07, 0x01, 0x02];
    let fallback = relay_line("s1", 1, &unknown, &mut unused, 0.0).unwrap();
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
        s.apply_locally(&make_button_frame(true, 0, button, 0x8000, 0x8000, 0));
        s.apply_locally(&make_move_frame(0, 0x9000, 0x9000, 0));
        s.apply_locally(&make_button_frame(false, 0, button, 0x9000, 0x9000, 0));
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
        s.apply_locally(
            format!(r#"{{"type":"pointer","action":"down","x":0.5,"y":0.5,"button":{button},"buttons":{mask}}}"#)
                .as_bytes(),
        );
        s.apply_locally(
            format!(r#"{{"type":"pointer","action":"move","x":0.6,"y":0.6,"buttons":{mask}}}"#)
                .as_bytes(),
        );
        s.apply_locally(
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
    s.apply_locally(&make_button_frame(true, 0, 5, 0x8000, 0x8000, 0));
    s.apply_locally(br#"{"type":"pointer","action":"down","x":0.5,"y":0.5,"button":5}"#);
    assert!(posted(&log).is_empty());

    s.apply_locally(&make_button_frame(true, 0, 3, 0x8000, 0x8000, 0));
    s.apply_locally(&make_button_frame(true, 0, 4, 0x8000, 0x8000, 0));
    clear(&log);
    s.release_held();
    let p = posted(&log);
    assert_eq!(p.len(), 2);
    assert_eq!(p[0].ty, CGEventType::OtherMouseUp);
    assert_eq!(p[0].button_number, 3);
    assert_eq!(p[1].ty, CGEventType::OtherMouseUp);
    assert_eq!(p[1].button_number, 4);

    let mut state = PointerTrack::default();
    for (button, mask) in [(3u8, 8), (4u8, 16)] {
        let down = frame_json(
            &make_button_frame(true, 0, button, 0x8000, 0x8000, 0),
            &mut state,
            uptime_seconds(),
        )
        .unwrap();
        assert_eq!(
            pointer_fields(&parse_json(&down)).5,
            Some(i64::from(button))
        );
        assert_eq!(state.down_mask(), mask);
        let mv = frame_json(
            &make_move_frame(0, 0x9000, 0x9000, 0),
            &mut state,
            uptime_seconds(),
        )
        .unwrap();
        assert_eq!(pointer_fields(&parse_json(&mv)).3, mask);
        let up = frame_json(
            &make_button_frame(false, 0, button, 0x9000, 0x9000, 0),
            &mut state,
            uptime_seconds(),
        )
        .unwrap();
        assert_eq!(pointer_fields(&parse_json(&up)).5, Some(i64::from(button)));
        assert_eq!(state.down_mask(), 0);
    }
}

// JSON messages, routing and classification tables.

#[test]
fn json_pointer_seq_rules() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    s.apply_locally(br#"{"type":"pointer","action":"move","x":0.1,"y":0.1,"seq":5}"#);
    s.apply_locally(br#"{"type":"pointer","action":"move","x":0.2,"y":0.2,"seq":5}"#);
    assert_eq!(posted(&log).len(), 1);
    // An older press still runs, without moving the sequence back.
    s.apply_locally(br#"{"type":"pointer","action":"down","x":0.2,"y":0.2,"seq":3,"button":0}"#);
    assert_eq!(posted(&log).len(), 2);
    assert_eq!(posted(&log)[1].click_state, 1);
    s.apply_locally(br#"{"type":"pointer","action":"move","x":0.3,"y":0.3,"seq":4,"buttons":1}"#);
    assert_eq!(posted(&log).len(), 2);
    s.apply_locally(br#"{"type":"pointer","action":"move","x":0.3,"y":0.3,"seq":6,"buttons":1}"#);
    assert_eq!(posted(&log).len(), 3);
    assert_eq!(posted(&log)[2].ty, CGEventType::LeftMouseDragged);
    // An unknown action is dropped.
    s.apply_locally(br#"{"type":"pointer","action":"hover","x":0.3,"y":0.3,"button":0}"#);
    assert_eq!(posted(&log).len(), 3);
}

#[test]
fn empty_bounds_drop_pointer_input() {
    let (mut s, log) = session(0.0, 0.0, 0.0, 0.0);
    s.apply_locally(&make_move_frame(0, 1, 1, 1));
    s.apply_locally(&make_button_frame(true, 0, 0, 1, 1, 2));
    s.apply_locally(&make_wheel_frame(0, true, true, 1, 1, 1.0, 1.0));
    s.apply_locally(br#"{"type":"wheel","x":0.5,"y":0.5,"dx":1,"dy":1}"#);
    assert!(posted(&log).is_empty());
    // Keys need no coordinates.
    s.apply_locally(&make_key_frame(true, 0, false, "KeyB"));
    s.apply_locally(&make_key_frame(false, 0, false, "KeyB"));
    assert_eq!(posted(&log).len(), 2);
    s.apply_locally(&make_key_frame(true, 0, false, "NoSuchKey"));
    assert_eq!(posted(&log).len(), 2);
}

#[test]
fn json_wheel_and_binary_multi_click() {
    let (mut s, log) = session(0.0, 0.0, 1001.0, 1001.0);
    s.apply_locally(br#"{"type":"wheel","x":0.5,"y":0.5,"dx":-2.5,"dy":40,"modifiers":4}"#);
    let p = posted(&log);
    assert_eq!(p[0].ty, CGEventType::ScrollWheel);
    assert_eq!(p[0].scroll_axis1, -40);
    assert_eq!(p[0].flags, CGEventFlags::MaskAlternate);
    assert_close(p[0].location.x, 500.0, 1e-9);

    clear(&log);
    for _ in 0..4 {
        s.apply_locally(&make_button_frame(true, 0, 0, 0x8000, 0x8000, 0));
        s.apply_locally(&make_button_frame(false, 0, 0, 0x8000, 0x8000, 0));
    }
    let counts: Vec<i64> = posted(&log).iter().map(|p| p.click_state).collect();
    assert_eq!(counts, vec![1, 1, 2, 2, 3, 3, 3, 3]);
    clear(&log);
    s.apply_locally(&make_button_frame(true, 0, 2, 0x8000, 0x8000, 0));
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

/// A shared window whose frame and focus a test controls; records how it was asked.
#[derive(Clone, Default)]
struct FakeWindow {
    state: Arc<Mutex<FakeWindowState>>,
}

#[derive(Default)]
struct FakeWindowState {
    frame: Option<CGRect>,
    cached: Option<CGRect>,
    can_focus: bool,
    fresh_reads: usize,
    focus_asks: usize,
}

impl WindowTarget for FakeWindow {
    fn frame(&mut self, fresh: bool) -> Option<CGRect> {
        let mut state = self.state.lock().unwrap();
        if fresh || state.cached.is_none() {
            state.fresh_reads += 1;
            state.cached = state.frame;
        }
        state.cached
    }

    fn bring_forward(&mut self) -> bool {
        let mut state = self.state.lock().unwrap();
        state.focus_asks += 1;
        state.can_focus
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(width, height))
}

#[test]
fn window_input_maps_into_the_window_and_presses_use_a_fresh_frame() {
    let (mut s, log) = session(0.0, 0.0, 3000.0, 2000.0);
    let window = FakeWindow::default();
    {
        let mut state = window.state.lock().unwrap();
        state.frame = Some(rect(100.0, 200.0, 401.0, 301.0));
        state.can_focus = true;
    }
    s.set_window(Some(Box::new(window.clone())));
    s.apply_locally(&make_move_frame(0, 0xFFFF, 0xFFFF, 1));
    assert_close(posted(&log)[0].location.x, 500.0, 1e-9);
    assert_close(posted(&log)[0].location.y, 500.0, 1e-9);

    // The window moved: moves may use the recent frame, a press reads it again.
    window.state.lock().unwrap().frame = Some(rect(1100.0, 200.0, 401.0, 301.0));
    clear(&log);
    s.apply_locally(&make_move_frame(0, 0, 0, 2));
    assert_close(posted(&log)[0].location.x, 100.0, 1e-9);
    s.apply_locally(&make_button_frame(true, 0, 0, 0, 0, 3));
    assert_close(posted(&log)[1].location.x, 1100.0, 1e-9);
    assert_eq!(posted(&log)[1].ty, CGEventType::LeftMouseDown);
    let state = window.state.lock().unwrap();
    assert_eq!(state.fresh_reads, 2);
    assert_eq!(state.focus_asks, 1);
}

#[test]
fn presses_and_keys_are_dropped_when_the_window_cannot_come_forward() {
    let (mut s, log) = session(0.0, 0.0, 3000.0, 2000.0);
    let window = FakeWindow::default();
    window.state.lock().unwrap().frame = Some(rect(0.0, 0.0, 101.0, 101.0));
    s.set_window(Some(Box::new(window.clone())));
    s.apply_locally(&make_button_frame(true, 0, 0, 0x8000, 0x8000, 1));
    s.apply_locally(&make_key_frame(true, 0, false, "KeyA"));
    s.handle_event(InputEvent::Json(parse_json(
        r#"{"type":"pointer","action":"down","x":0.5,"y":0.5,"button":0}"#,
    )));
    assert!(posted(&log).is_empty());
    // Releases always go out, moves and wheel do not need focus.
    s.apply_locally(&make_button_frame(false, 0, 0, 0x8000, 0x8000, 2));
    s.apply_locally(&make_key_frame(false, 0, false, "KeyA"));
    s.apply_locally(&make_move_frame(0, 0x8000, 0x8000, 3));
    s.apply_locally(&make_wheel_frame(0, true, true, 0x8000, 0x8000, 0.0, 3.0));
    let types: Vec<CGEventType> = posted(&log).iter().map(|p| p.ty).collect();
    assert_eq!(
        types,
        vec![
            CGEventType::LeftMouseUp,
            CGEventType::KeyUp,
            CGEventType::MouseMoved,
            CGEventType::ScrollWheel
        ]
    );
}

#[test]
fn a_release_still_goes_out_when_the_window_is_gone() {
    let (mut s, log) = session(0.0, 0.0, 3000.0, 2000.0);
    let window = FakeWindow::default();
    {
        let mut state = window.state.lock().unwrap();
        state.frame = Some(rect(10.0, 20.0, 101.0, 101.0));
        state.can_focus = true;
    }
    s.set_window(Some(Box::new(window.clone())));
    s.apply_locally(&make_button_frame(true, 0, 0, 0, 0, 1));
    window.state.lock().unwrap().frame = None;
    s.apply_locally(&make_button_frame(false, 0, 0, 0xFFFF, 0xFFFF, 2));
    let p = posted(&log);
    assert_eq!(p.len(), 2);
    assert_eq!(p[1].ty, CGEventType::LeftMouseUp);
    assert_close(p[1].location.x, 10.0, 1e-9);
    assert_close(p[1].location.y, 20.0, 1e-9);
}

#[test]
fn following_a_tab_keeps_what_is_held() {
    let (mut s, log) = session(0.0, 0.0, 3000.0, 2000.0);
    let old_tab = FakeWindow::default();
    {
        let mut state = old_tab.state.lock().unwrap();
        state.frame = Some(rect(0.0, 39.0, 421.0, 880.0));
        state.can_focus = true;
    }
    s.set_window(Some(Box::new(old_tab.clone())));
    // Cmd held, then Shift+] switches the tab; the next tab takes the input.
    s.apply_locally(&make_key_frame(true, 0x08, false, "MetaLeft"));
    let new_tab = FakeWindow::default();
    {
        let mut state = new_tab.state.lock().unwrap();
        state.frame = Some(rect(0.0, 39.0, 421.0, 880.0));
        state.can_focus = true;
    }
    clear(&log);
    s.follow_window(Box::new(new_tab.clone()));
    assert!(posted(&log).is_empty(), "nothing is released by following");
    s.apply_locally(&make_key_frame(true, 0x08, false, "KeyT"));
    s.apply_locally(&make_key_frame(false, 0x08, false, "KeyT"));
    s.apply_locally(&make_key_frame(false, 0, false, "MetaLeft"));
    let types: Vec<CGEventType> = posted(&log).iter().map(|p| p.ty).collect();
    assert_eq!(
        types,
        vec![
            CGEventType::KeyDown,
            CGEventType::KeyUp,
            CGEventType::FlagsChanged
        ]
    );
    assert_eq!(new_tab.state.lock().unwrap().focus_asks, 1);
}

#[test]
fn helper_positions_are_rewritten_from_the_window_to_its_display() {
    let window = rect(1000.0, 500.0, 401.0, 201.0);
    let display = rect(0.0, 0.0, 2001.0, 1001.0);
    // Window centre (1200, 600) is (0.6, 0.6) of the display.
    let moved = retarget_input(&make_move_frame(3, 0x8000, 0x8000, 9), window, display);
    let frame = PackedInput::decode(&moved).unwrap();
    let PackedInput::MouseMove {
        modifiers,
        x,
        y,
        seq,
    } = frame
    else {
        panic!("not a move: {frame:?}");
    };
    assert_eq!((modifiers, seq), (3, 9));
    assert_close(normalized(x), 0.6, 1e-4);
    assert_close(normalized(y), 0.6, 1e-4);

    let pressed = retarget_input(
        &make_button_frame(true, 0, 0, 0, 0xFFFF, 1),
        window,
        display,
    );
    let PackedInput::MouseButton { x, y, .. } = PackedInput::decode(&pressed).unwrap() else {
        panic!("not a button");
    };
    assert_close(normalized(x), 0.5, 1e-4);
    assert_close(normalized(y), 0.7, 1e-4);

    let wheel = make_wheel_frame(0, true, true, 0, 0, 1.5, -2.0);
    let wheeled = retarget_input(&wheel, window, display);
    assert_eq!(wheeled.len(), wheel.len());
    assert_eq!(&wheeled[7..], &wheel[7..]);

    let key = make_key_frame(true, 0, false, "KeyA");
    assert_eq!(retarget_input(&key, window, display), key);

    let json = br#"{"type":"pointer","action":"down","x":0.5,"y":1,"button":0}"#;
    let rewritten = retarget_input(json, window, display);
    match decode_json_input(&rewritten).unwrap() {
        JsonInputMessage::Pointer { x, y, action, .. } => {
            assert_close(x, 0.6, 1e-9);
            assert_close(y, 0.7, 1e-9);
            assert_eq!(action, PointerAction::Down);
        }
        other => panic!("not a pointer: {other:?}"),
    }
    let text = br#"{"type":"text","text":"x"}"#;
    assert_eq!(retarget_input(text, window, display), text.to_vec());
    // Positions outside the display are clamped to its edge.
    let off = retarget_input(
        &make_move_frame(0, 0xFFFF, 0, 1),
        rect(1900.0, 0.0, 401.0, 101.0),
        display,
    );
    let PackedInput::MouseMove { x, .. } = PackedInput::decode(&off).unwrap() else {
        panic!("not a move");
    };
    assert_eq!(x, 0xFFFF);
}
