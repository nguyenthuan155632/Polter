//! Small stills of one window for the window switcher, on X11: the window's own pixels are read
//! (through Composite when the server has it), scaled down and encoded as JPEG in memory.
//! Nothing is written to disk. Wayland sessions have no window stills.

use polter_desktop::Desktop;

use super::convert::{scale, BufferPool};
use crate::error::MediaError;
use crate::limits::still_size;

/// JPEG quality of a still, as on macOS.
pub const STILL_QUALITY: f64 = 0.7;

/// Whether this session can take window stills (an X11 session).
pub fn stills_supported() -> bool {
    matches!(polter_desktop::detect(), Desktop::X11)
}

/// A JPEG of client window `window_id` (an X11 window id as listed in `_NET_CLIENT_LIST`)
/// alone, without its frame, at most `max_width` pixels wide. [`MediaError::WindowNotFound`]
/// when the window is not listed or not shown now.
pub fn window_still(window_id: u32, max_width: u32) -> Result<Vec<u8>, MediaError> {
    if !stills_supported() {
        return Err(MediaError::Message(
            "Window stills need an X11 session.".into(),
        ));
    }
    still_of(None, window_id, max_width)
}

/// [`window_still`] on the X display `display` (`None`: `DISPLAY`).
pub(crate) fn still_of(
    display: Option<&str>,
    window_id: u32,
    max_width: u32,
) -> Result<Vec<u8>, MediaError> {
    let picture = super::x11::window_picture(display, window_id)?;
    let (width, height) = still_size(
        (picture.width() as f64, picture.height() as f64),
        1.0,
        max_width,
    )
    .ok_or(MediaError::WindowNotFound)?;
    let small = scale(
        &picture,
        width as usize,
        height as usize,
        &mut BufferPool::default(),
    );
    super::jpeg::encode(&small, (STILL_QUALITY * 100.0).round() as u8)
        .ok_or_else(|| MediaError::Message("The picture could not be encoded.".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linux::xvfb::{Client, VirtualDisplay};

    #[test]
    fn stills_are_jpegs_of_shown_windows() {
        let Some(display) = VirtualDisplay::start() else {
            return;
        };
        let name = Some(display.name.as_str());
        let client = Client::connect(&display);
        let window = client.window(30, 30, 300, 180, 0x20_80c0);
        let data = still_of(name, window, 120).unwrap();
        assert_eq!(&data[..3], &[0xFF, 0xD8, 0xFF]);
        assert_eq!(&data[data.len() - 2..], &[0xFF, 0xD9]);
        let sof = data.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        // 300x180 scaled to 120 wide: 120x72 (height, then width).
        assert_eq!(&data[sof + 5..sof + 9], &[0, 72, 0, 120]);
        // A small window is not blown up.
        assert!(still_of(name, window, 1000).is_ok());

        client.unmap(window);
        assert!(matches!(
            still_of(name, window, 120),
            Err(MediaError::WindowNotFound)
        ));
        assert!(matches!(
            still_of(name, 0x7fff_fff0, 120),
            Err(MediaError::WindowNotFound)
        ));
    }
}
