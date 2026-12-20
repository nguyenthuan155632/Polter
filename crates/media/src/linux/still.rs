//! Small stills of one window for the window switcher: on X11 the window's own pixels are read
//! (through Composite when the server has it), on wlroots the compositor copies the toplevel
//! (ext-image-copy-capture); either is scaled down and encoded as JPEG in memory. Nothing is
//! written to disk. Other Wayland sessions have no window stills.

use polter_desktop::Desktop;

use super::convert::{scale, BufferPool};
use crate::error::MediaError;
use crate::limits::still_size;
use crate::pixel::PixelBuffer;

/// JPEG quality of a still, as on macOS.
pub const STILL_QUALITY: f64 = 0.7;

/// Whether this session can take window stills: an X11 session, or a wlroots compositor that
/// lists its toplevels and copies one of them.
pub fn stills_supported() -> bool {
    match polter_desktop::detect() {
        Desktop::X11 => true,
        Desktop::Wlroots => super::toplevel::offered(),
        _ => false,
    }
}

/// A JPEG of window `window_id` alone, without its frame, at most `max_width` pixels wide: an
/// X11 client window (as listed in `_NET_CLIENT_LIST`), or a wlroots toplevel (a number from
/// `toplevel::list`). [`MediaError::WindowNotFound`] when the window is not listed or not
/// shown now.
pub fn window_still(window_id: u32, max_width: u32) -> Result<Vec<u8>, MediaError> {
    match polter_desktop::detect() {
        Desktop::X11 => still_of(None, window_id, max_width),
        Desktop::Wlroots if super::toplevel::offered() => {
            small_jpeg(&super::ext_capture::window_picture(window_id)?, max_width)
        }
        _ => Err(MediaError::Message(
            "Window stills need an X11 session or a wlroots compositor that copies windows.".into(),
        )),
    }
}

/// [`window_still`] on the X display `display` (`None`: `DISPLAY`).
pub(crate) fn still_of(
    display: Option<&str>,
    window_id: u32,
    max_width: u32,
) -> Result<Vec<u8>, MediaError> {
    small_jpeg(&super::x11::window_picture(display, window_id)?, max_width)
}

/// `picture` scaled down to at most `max_width` pixels wide, as a JPEG.
fn small_jpeg(picture: &PixelBuffer, max_width: u32) -> Result<Vec<u8>, MediaError> {
    let (width, height) = still_size(
        (picture.width() as f64, picture.height() as f64),
        1.0,
        max_width,
    )
    .ok_or(MediaError::WindowNotFound)?;
    let small = scale(
        picture,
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
