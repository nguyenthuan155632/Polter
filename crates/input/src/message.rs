//! Data-channel input messages: the binary frames and the JSON messages the viewer sends,
//! decoded into plain values with no platform calls.

use crate::json::{self, Value};

/// Binary frame tag: mouse move.
pub const BIN_MOUSE_MOVE: u8 = 0x01;
/// Binary frame tag: mouse button down.
pub const BIN_MOUSE_DOWN: u8 = 0x02;
/// Binary frame tag: mouse button up.
pub const BIN_MOUSE_UP: u8 = 0x03;
/// Binary frame tag: wheel.
pub const BIN_WHEEL: u8 = 0x04;
/// Binary frame tag: key down.
pub const BIN_KEY_DOWN: u8 = 0x05;
/// Binary frame tag: key up.
pub const BIN_KEY_UP: u8 = 0x06;

/// A decoded binary input frame (tags 0x01 to 0x06, little-endian fields).
#[derive(Clone, Debug, PartialEq)]
pub enum PackedInput {
    /// Pointer moved to normalized `x`, `y` (0..=65535).
    MouseMove {
        /// Modifier bits (1 Shift, 2 Control, 4 Option, 8 Command, 16 Caps Lock).
        modifiers: u8,
        /// Horizontal position, 0..=65535 across the display.
        x: u16,
        /// Vertical position, 0..=65535 down the display.
        y: u16,
        /// Pointer sequence number, 0 when absent.
        seq: u32,
    },
    /// A mouse button changed state.
    MouseButton {
        /// `true` for a press.
        down: bool,
        /// Modifier bits.
        modifiers: u8,
        /// DOM button number.
        button: u8,
        /// Horizontal position.
        x: u16,
        /// Vertical position.
        y: u16,
        /// Pointer sequence number, 0 when absent.
        seq: u32,
    },
    /// Scroll wheel deltas in DOM direction.
    Wheel {
        /// Modifier bits.
        modifiers: u8,
        /// Deltas are pixels (else lines).
        pixel_units: bool,
        /// `x` and `y` carry the pointer position.
        has_position: bool,
        /// Horizontal position.
        x: u16,
        /// Vertical position.
        y: u16,
        /// Horizontal delta.
        dx: f32,
        /// Vertical delta.
        dy: f32,
    },
    /// A physical key changed state.
    Key {
        /// `true` for a press.
        down: bool,
        /// Modifier bits.
        modifiers: u8,
        /// The press is an auto-repeat.
        auto_repeat: bool,
        /// DOM `KeyboardEvent.code`.
        code: String,
    },
}

fn u16_le(b: &[u8], at: usize) -> u16 {
    u16::from(b[at]) | (u16::from(b[at + 1]) << 8)
}

fn u32_le(b: &[u8], at: usize) -> u32 {
    u32::from(b[at])
        | (u32::from(b[at + 1]) << 8)
        | (u32::from(b[at + 2]) << 16)
        | (u32::from(b[at + 3]) << 24)
}

impl PackedInput {
    /// Decodes one binary frame; `None` for unknown tags, wrong lengths or invalid fields.
    pub fn decode(data: &[u8]) -> Option<PackedInput> {
        let tag = *data.first()?;
        let count = data.len();
        match tag {
            BIN_MOUSE_MOVE => {
                if count != 10 {
                    return None;
                }
                Some(PackedInput::MouseMove {
                    modifiers: data[1],
                    x: u16_le(data, 2),
                    y: u16_le(data, 4),
                    seq: u32_le(data, 6),
                })
            }
            BIN_MOUSE_DOWN | BIN_MOUSE_UP => {
                if count != 11 {
                    return None;
                }
                Some(PackedInput::MouseButton {
                    down: tag == BIN_MOUSE_DOWN,
                    modifiers: data[1],
                    button: data[2],
                    x: u16_le(data, 3),
                    y: u16_le(data, 5),
                    seq: u32_le(data, 7),
                })
            }
            BIN_WHEEL => {
                if count != 15 {
                    return None;
                }
                let flags = data[2];
                let dx = f32::from_bits(u32_le(data, 7));
                let dy = f32::from_bits(u32_le(data, 11));
                if !dx.is_finite() || !dy.is_finite() {
                    return None;
                }
                Some(PackedInput::Wheel {
                    modifiers: data[1],
                    pixel_units: flags & 1 != 0,
                    has_position: flags & 2 != 0,
                    x: u16_le(data, 3),
                    y: u16_le(data, 5),
                    dx,
                    dy,
                })
            }
            BIN_KEY_DOWN | BIN_KEY_UP => {
                if count < 4 {
                    return None;
                }
                let code_size = usize::from(data[3]);
                if code_size == 0 || count != 4 + code_size {
                    return None;
                }
                let code = std::str::from_utf8(&data[4..]).ok()?.to_owned();
                Some(PackedInput::Key {
                    down: tag == BIN_KEY_DOWN,
                    modifiers: data[1],
                    auto_repeat: data[2] != 0,
                    code,
                })
            }
            _ => None,
        }
    }
}

/// The `action` of a JSON pointer message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    /// `"move"`.
    Move,
    /// `"down"`.
    Down,
    /// `"up"`.
    Up,
    /// Any other string.
    Other,
}

/// The `phase` of a JSON magnify message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MagnifyPhase {
    /// `"begin"`.
    Begin,
    /// `"change"`.
    Change,
    /// `"end"`.
    End,
    /// Missing, not a string, or any other string.
    Other,
}

/// A decoded JSON input message. Fields hold the values after the protocol's defaults.
#[derive(Clone, Debug, PartialEq)]
pub enum JsonInputMessage {
    /// `{"type":"pointer"}`: move, press or release at a normalized point.
    Pointer {
        /// Normalized horizontal position.
        x: f64,
        /// Normalized vertical position.
        y: f64,
        /// What happened.
        action: PointerAction,
        /// DOM `buttons` mask, 0 when absent.
        buttons: i64,
        /// Positive `seq` truncated to 32 bits, 0 when absent or not positive.
        seq: u32,
        /// DOM `button`, when it is an integer.
        button: Option<i64>,
        /// `clickCount`, when it is an integer.
        click_run: Option<i64>,
        /// Modifier bits, 0 when absent.
        modifiers: i64,
    },
    /// `{"type":"magnify"}`: trackpad pinch.
    Magnify {
        /// Normalized horizontal position.
        x: f64,
        /// Normalized vertical position.
        y: f64,
        /// Finite magnification delta.
        amount: f64,
        /// Gesture phase.
        phase: MagnifyPhase,
    },
    /// `{"type":"wheel"}`: pixel scroll at a normalized point.
    Wheel {
        /// Normalized horizontal position.
        x: f64,
        /// Normalized vertical position.
        y: f64,
        /// Horizontal DOM delta.
        dx: f64,
        /// Vertical DOM delta.
        dy: f64,
        /// Modifier bits, 0 when absent.
        modifiers: i64,
    },
    /// `{"type":"key"}`: physical key press or release.
    Key {
        /// DOM `KeyboardEvent.code`.
        code: String,
        /// `true` for `"down"`.
        down: bool,
        /// Modifier bits, 0 when absent.
        modifiers: i64,
        /// `repeat` is `true`.
        auto_repeat: bool,
    },
    /// `{"type":"text"}`: text typed as Unicode keyboard events.
    Text {
        /// The text.
        text: String,
    },
}

/// Any input message from the data channel.
#[derive(Clone, Debug, PartialEq)]
pub enum InputEvent {
    /// A binary frame.
    Binary(PackedInput),
    /// A JSON message.
    Json(JsonInputMessage),
}

impl InputEvent {
    /// Whether the event starts something only the focused window should get: a button press,
    /// a key press or typed text. Moves, releases, wheel and pinch go where the pointer is.
    pub fn needs_focus(&self) -> bool {
        match self {
            InputEvent::Binary(PackedInput::MouseButton { down, .. })
            | InputEvent::Binary(PackedInput::Key { down, .. })
            | InputEvent::Json(JsonInputMessage::Key { down, .. }) => *down,
            InputEvent::Json(JsonInputMessage::Pointer { action, .. }) => {
                *action == PointerAction::Down
            }
            InputEvent::Json(JsonInputMessage::Text { .. }) => true,
            _ => false,
        }
    }
}

/// Decodes a data-channel input message: JSON when it starts with `{`, binary otherwise.
pub fn decode_input(data: &[u8]) -> Option<InputEvent> {
    let first = *data.first()?;
    if first != b'{' {
        return PackedInput::decode(data).map(InputEvent::Binary);
    }
    decode_json_input(data).map(InputEvent::Json)
}

/// Decodes a JSON input message; the single JSON entry point of the input protocol.
pub fn decode_json_input(data: &[u8]) -> Option<JsonInputMessage> {
    let message = json::parse(data)?;
    if !matches!(message, Value::Object(_)) {
        return None;
    }
    json_message_from_value(&message)
}

fn number(message: &Value, key: &str) -> Option<f64> {
    message.get(key)?.as_f64()
}

fn int(message: &Value, key: &str) -> Option<i64> {
    message.get(key)?.as_i64()
}

fn string<'a>(message: &'a Value, key: &str) -> Option<&'a str> {
    message.get(key)?.as_str()
}

fn json_message_from_value(message: &Value) -> Option<JsonInputMessage> {
    match string(message, "type")? {
        "pointer" => {
            let x = number(message, "x")?;
            let y = number(message, "y")?;
            let action = match string(message, "action")? {
                "move" => PointerAction::Move,
                "down" => PointerAction::Down,
                "up" => PointerAction::Up,
                _ => PointerAction::Other,
            };
            let seq = match int(message, "seq") {
                Some(s) if s > 0 => s as u32,
                _ => 0,
            };
            Some(JsonInputMessage::Pointer {
                x,
                y,
                action,
                buttons: int(message, "buttons").unwrap_or(0),
                seq,
                button: int(message, "button"),
                click_run: int(message, "clickCount"),
                modifiers: int(message, "modifiers").unwrap_or(0),
            })
        }
        "magnify" => {
            let x = number(message, "x")?;
            let y = number(message, "y")?;
            let amount = number(message, "amount")?;
            if !amount.is_finite() {
                return None;
            }
            let phase = match string(message, "phase") {
                Some("begin") => MagnifyPhase::Begin,
                Some("change") => MagnifyPhase::Change,
                Some("end") => MagnifyPhase::End,
                _ => MagnifyPhase::Other,
            };
            Some(JsonInputMessage::Magnify {
                x,
                y,
                amount,
                phase,
            })
        }
        "wheel" => Some(JsonInputMessage::Wheel {
            x: number(message, "x")?,
            y: number(message, "y")?,
            dx: number(message, "dx")?,
            dy: number(message, "dy")?,
            modifiers: int(message, "modifiers").unwrap_or(0),
        }),
        "key" => {
            let code = string(message, "code")?;
            let down = match string(message, "action")? {
                "down" => true,
                "up" => false,
                _ => return None,
            };
            Some(JsonInputMessage::Key {
                code: code.to_owned(),
                down,
                modifiers: int(message, "modifiers").unwrap_or(0),
                auto_repeat: message.get("repeat").and_then(Value::as_bool) == Some(true),
            })
        }
        "text" => Some(JsonInputMessage::Text {
            text: string(message, "text")?.to_owned(),
        }),
        _ => None,
    }
}

/// Signed distance between two wrapping sequence numbers.
pub fn seq_delta(seq: u32, last: u32) -> i32 {
    seq.wrapping_sub(last) as i32
}

/// What a data-channel message is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataChannelMessage {
    /// Remote input: hand it to the input session.
    Input,
    /// `video-ready`: the viewer has a picture.
    PictureReady,
    /// `request-keyframe`: the viewer asks for a keyframe.
    RequestKeyframe,
}

/// Text the viewer sends once it shows a picture.
pub const MSG_PICTURE_SHOWN: &[u8] = b"video-ready";
/// Text the viewer sends to ask for a keyframe.
pub const MSG_WANT_INTRA: &[u8] = b"request-keyframe";

/// Routes one data-channel message the way the media engine does.
pub fn classify_data_channel_message(data: &[u8]) -> DataChannelMessage {
    match data.first() {
        Some(&first) if (BIN_MOUSE_MOVE..=BIN_KEY_UP).contains(&first) => DataChannelMessage::Input,
        _ if data == MSG_PICTURE_SHOWN => DataChannelMessage::PictureReady,
        _ if data == MSG_WANT_INTRA => DataChannelMessage::RequestKeyframe,
        _ => DataChannelMessage::Input,
    }
}
