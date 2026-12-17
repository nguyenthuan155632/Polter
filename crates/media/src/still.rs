//! Small stills of one window for the window switcher: ScreenCaptureKit's screenshot manager
//! (macOS 14 and later) renders the window alone at the still's size, and AppKit encodes it as
//! JPEG. Nothing is written to disk.

use std::ptr::NonNull;
use std::sync::mpsc;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::AnyObject;
use objc2::AnyThread;
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImageCompressionFactor};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSDictionary, NSError, NSNumber};
use objc2_screen_capture_kit::{
    SCCaptureResolutionType, SCContentFilter, SCScreenshotManager, SCShareableContent,
    SCStreamConfiguration, SCWindow,
};

use crate::error::MediaError;
use crate::limits::still_size;

/// JPEG quality of a still.
pub const STILL_QUALITY: f64 = 0.7;
/// How long one shareable-content query serves the stills asked for after it.
const CONTENT_FRESH: Duration = Duration::from_secs(1);
/// Longest wait for ScreenCaptureKit; the caller gives up sooner.
const SYSTEM_WAIT: Duration = Duration::from_secs(3);

/// Moves a framework object between threads.
struct SendBox<T>(T);
// SAFETY: Only immutable snapshots (shareable content, a finished CGImage) are moved, from the
// completion-handler thread to the one thread that uses them afterwards.
unsafe impl<T> Send for SendBox<T> {}

/// The latest shareable content, and when it was read.
static CONTENT: Mutex<Option<(Instant, SendBox<Retained<SCShareableContent>>)>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn system_error(error: &NSError) -> MediaError {
    MediaError::System(error.localizedDescription().to_string())
}

fn no_answer() -> MediaError {
    MediaError::Message("Screen capture did not answer in time.".into())
}

/// Whether this system can take window stills (the screenshot manager needs macOS 14).
pub fn stills_supported() -> bool {
    objc2::available!(macos = 14.0)
}

/// On-screen shareable content, read again at most once per [`CONTENT_FRESH`]: a burst of
/// stills shares one query (the lock is only taken by stills, never by streams or input).
fn fresh_content() -> Result<Retained<SCShareableContent>, MediaError> {
    let mut cached = lock(&CONTENT);
    if let Some((at, content)) = cached.as_ref() {
        if at.elapsed() < CONTENT_FRESH {
            return Ok(content.0.clone());
        }
    }
    type Delivery = Result<SendBox<Retained<SCShareableContent>>, MediaError>;
    let (tx, rx) = mpsc::channel::<Delivery>();
    let block = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes valid objects or null; retaining keeps them alive.
            let result = match (unsafe { Retained::retain(content) }, unsafe {
                error.as_ref()
            }) {
                (_, Some(error)) => Err(system_error(error)),
                (Some(content), None) => Ok(SendBox(content)),
                (None, None) => Err(MediaError::Message("No shareable content.".into())),
            };
            let _ = tx.send(result);
        },
    );
    // SAFETY: The block matches the completion handler signature.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            true, true, &block,
        );
    }
    drop(block);
    let content = rx.recv_timeout(SYSTEM_WAIT).map_err(|_| no_answer())??.0;
    *cached = Some((Instant::now(), SendBox(content.clone())));
    Ok(content)
}

fn find_window(content: &SCShareableContent, window_id: u32) -> Option<Retained<SCWindow>> {
    // SAFETY: Reading the immutable window list and its immutable properties.
    unsafe { content.windows() }
        .iter()
        .find(|window| unsafe { window.windowID() } == window_id)
}

/// A JPEG of window `window_id` alone, its shape kept, at most `max_width` pixels wide.
/// [`MediaError::WindowNotFound`] when the window is not shareable on screen now.
pub fn window_still(window_id: u32, max_width: u32) -> Result<Vec<u8>, MediaError> {
    if !stills_supported() {
        return Err(MediaError::Message(
            "Window stills need macOS 14 or later.".into(),
        ));
    }
    let image = autoreleasepool(|_| -> Result<SendBox<CFRetained<CGImage>>, MediaError> {
        let content = fresh_content()?;
        let window = find_window(&content, window_id).ok_or(MediaError::WindowNotFound)?;
        // SAFETY: A shareable window makes a valid desktop independent filter; reading
        // immutable geometry is fine on macOS 14+ (checked above).
        let (filter, frame, scale) = unsafe {
            let filter = SCContentFilter::initWithDesktopIndependentWindow(
                SCContentFilter::alloc(),
                &window,
            );
            let scale = f64::from(filter.pointPixelScale());
            (filter, window.frame(), scale)
        };
        let (width, height) = still_size((frame.size.width, frame.size.height), scale, max_width)
            .ok_or(MediaError::WindowNotFound)?;
        // SAFETY: Creating an empty configuration.
        let config = unsafe { SCStreamConfiguration::new() };
        // SAFETY: Setting documented configuration properties available on macOS 14.
        unsafe {
            config.setWidth(width as usize);
            config.setHeight(height as usize);
            config.setScalesToFit(true);
            config.setPreservesAspectRatio(true);
            config.setShowsCursor(false);
            config.setIgnoreShadowsSingleWindow(true);
            // Rendered from the window's point size, not its full pixel size.
            config.setCaptureResolution(SCCaptureResolutionType::Nominal);
        }
        type Delivery = Result<SendBox<CFRetained<CGImage>>, MediaError>;
        let (tx, rx) = mpsc::channel::<Delivery>();
        let block = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes a valid image or null, and a valid error or null;
            // retaining keeps the image alive past the handler.
            let result = match (NonNull::new(image), unsafe { error.as_ref() }) {
                (_, Some(error)) => Err(system_error(error)),
                (Some(image), None) => Ok(SendBox(unsafe { CFRetained::retain(image) })),
                (None, None) => Err(MediaError::Message("No picture was taken.".into())),
            };
            let _ = tx.send(result);
        });
        // SAFETY: Filter and configuration are valid; the block matches the handler signature.
        unsafe {
            SCScreenshotManager::captureImageWithFilter_configuration_completionHandler(
                &filter,
                &config,
                Some(&block),
            );
        }
        drop(block);
        rx.recv_timeout(SYSTEM_WAIT).map_err(|_| no_answer())?
    })?;
    autoreleasepool(|_| jpeg(&image.0))
}

/// Encodes a picture as JPEG at [`STILL_QUALITY`] (ImageIO, through AppKit).
fn jpeg(image: &CGImage) -> Result<Vec<u8>, MediaError> {
    let rep = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), image);
    let quality = NSNumber::new_f64(STILL_QUALITY);
    // SAFETY: The key is AppKit's constant; the value is the number it documents.
    let properties: Retained<NSDictionary<_, AnyObject>> =
        unsafe { NSDictionary::from_slices(&[NSImageCompressionFactor], &[quality.as_ref()]) };
    // SAFETY: A bitmap made from a CGImage can be encoded with these properties.
    let data =
        unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::JPEG, &properties) }
            .ok_or_else(|| MediaError::Message("The picture could not be encoded.".into()))?;
    Ok(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_graphics::{
        CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGImageAlphaInfo,
    };

    /// A made-up picture (no capture): a light page with dark, text-like strokes.
    fn page(width: usize, height: usize) -> CFRetained<CGImage> {
        let mut pixels = vec![0u8; width * height * 4];
        for y in 0..height {
            for x in 0..width {
                let ink = (y % 14 < 9) && ((x * 7 + y * 3) % 11 < 5) && x % 60 < 52;
                let value = if ink { 40 } else { 235 };
                let at = (y * width + x) * 4;
                pixels[at..at + 4].copy_from_slice(&[value, value, value, 255]);
            }
        }
        let space = CGColorSpace::new_device_rgb().unwrap();
        // SAFETY: The buffer holds `height` rows of `width * 4` bytes and outlives the context.
        let context = unsafe {
            CGBitmapContextCreate(
                pixels.as_mut_ptr().cast(),
                width,
                height,
                8,
                width * 4,
                Some(&space),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        }
        .unwrap();
        CGBitmapContextCreateImage(Some(&context)).unwrap()
    }

    #[test]
    fn a_still_is_a_jpeg_of_its_picture() {
        let image = page(360, 240);
        let started = Instant::now();
        let data = autoreleasepool(|_| jpeg(&image)).unwrap();
        let took = started.elapsed();
        assert_eq!(&data[..3], &[0xFF, 0xD8, 0xFF]);
        assert_eq!(&data[data.len() - 2..], &[0xFF, 0xD9]);
        assert!(data.len() < 150_000, "{} bytes", data.len());
        eprintln!("360x240 still: {} bytes, encoded in {took:?}", data.len());
    }
}
