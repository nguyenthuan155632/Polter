//! The Windows capture backend: `polter-win-media`'s screen capture (Desktop Duplication, then
//! Windows.Graphics.Capture, then GDI) of one display. Frames stay Direct3D textures; the
//! pointer is never in the picture, so its stock shape goes to the viewer as a CSS cursor.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use polter_desktop::Output;
use polter_win_media::capture::{CaptureConfig, CaptureEvent, ScreenCapture};

use crate::error::MediaError;
use crate::linux::source::{CaptureSource, SourceEvents, SourceOptions};
use crate::pixel::PixelBuffer;
use crate::policy::CursorReport;

/// Starts capturing `output`.
pub(crate) fn start(
    output: &Output,
    options: SourceOptions,
    events: Arc<dyn SourceEvents>,
) -> Result<Box<dyn CaptureSource>, MediaError> {
    let display_id = output.id;
    let mut config = CaptureConfig::new(display_id);
    config.fps = fps_u32(options.fps);
    let mut size = (0usize, 0usize);
    let mut shape = "";
    let mut secure = false;
    let sink = move |event: CaptureEvent| match event {
        CaptureEvent::Frame(frame) => {
            let now = (frame.width as usize, frame.height as usize);
            if now != size {
                size = now;
                events.resized(now.0, now.1);
            }
            events.frame(PixelBuffer::from_frame(&frame), frame.timestamp_ns);
        }
        CaptureEvent::CursorShape(s) => {
            if s.css != shape {
                shape = s.css;
                events.cursor(CursorReport::Shape(s.css));
            }
        }
        CaptureEvent::Cursor(_) => {}
        CaptureEvent::Backend(kind) => eprintln!("Screen capture: using {kind:?}"),
        CaptureEvent::Unavailable(kind, why) => {
            eprintln!("Screen capture: {kind:?} is not available: {why}")
        }
        CaptureEvent::SecureDesktop(on) => {
            if on != secure {
                secure = on;
                if on {
                    eprintln!(
                        "Screen capture: a secure desktop (UAC prompt, lock screen) is shown"
                    );
                }
            }
        }
        CaptureEvent::Interrupted(why) => {
            if polter_win_media::display::display(display_id).is_none() {
                events.failed(MediaError::DisplayUnavailable);
            } else {
                eprintln!("Screen capture interrupted: {why}");
            }
        }
    };
    let capture = ScreenCapture::start(config, Box::new(sink)).map_err(MediaError::Message)?;
    Ok(Box::new(WinSource {
        capture: Mutex::new(Some(capture)),
        stopped: AtomicBool::new(false),
    }))
}

fn fps_u32(fps: i64) -> u32 {
    u32::try_from(fps.clamp(1, 240)).unwrap_or(30)
}

struct WinSource {
    capture: Mutex<Option<ScreenCapture>>,
    stopped: AtomicBool,
}

impl CaptureSource for WinSource {
    fn set_fps(&self, fps: i64) {
        if let Some(c) = self
            .capture
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            c.set_fps(fps_u32(fps));
        }
    }

    /// The pointer is never drawn into Windows captures: the viewer shows it.
    fn set_show_cursor(&self, _show: bool) {}

    fn stop(&mut self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        let capture = self
            .capture
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(c) = capture {
            c.stop();
        }
    }
}

impl Drop for WinSource {
    fn drop(&mut self) {
        self.stop();
    }
}
