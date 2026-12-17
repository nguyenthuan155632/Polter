//! Foundation-backed path helpers of the macOS host.

use objc2::rc::autoreleasepool;
use objc2_foundation::{
    NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSString, NSURL, NSUUID,
};
use std::path::{Path, PathBuf};

/// Last path component of a file URL made from `path`: relative paths resolve against the
/// working directory and `~` expands to a home directory.
pub(crate) fn file_url_last_path_component(path: &str) -> String {
    autoreleasepool(|_| {
        let full = if path.is_empty() {
            match std::env::current_dir() {
                Ok(cwd) => cwd.to_string_lossy().into_owned(),
                Err(_) => return String::new(),
            }
        } else if path.starts_with('~') {
            NSString::from_str(path)
                .stringByExpandingTildeInPath()
                .to_string()
        } else {
            path.to_string()
        };
        let url = NSURL::fileURLWithPath(&NSString::from_str(&full));
        url.lastPathComponent()
            .map(|s| s.to_string())
            .unwrap_or_default()
    })
}

/// Extension of `dir/filename` as a file URL reports it (empty when there is none).
pub(crate) fn file_url_path_extension(dir: &Path, filename: &str) -> String {
    autoreleasepool(|_| {
        let base = NSURL::fileURLWithPath(&NSString::from_str(&dir.to_string_lossy()));
        base.URLByAppendingPathComponent(&NSString::from_str(filename))
            .and_then(|u| u.pathExtension())
            .map(|s| s.to_string())
            .unwrap_or_default()
    })
}

/// Resolves symlinks and standardizes `path` the way a file URL does (also dropping a
/// `/private` prefix when the shorter path names the same file).
pub fn resolve_canonical_path(path: &str) -> String {
    autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        url.URLByResolvingSymlinksInPath()
            .and_then(|u| u.URLByStandardizingPath())
            .and_then(|u| u.path())
            .map(|s| s.to_string())
            .unwrap_or_else(|| path.to_string())
    })
}

/// The per-user temporary directory.
pub fn scratch_folder() -> PathBuf {
    autoreleasepool(|_| PathBuf::from(objc2_foundation::NSTemporaryDirectory().to_string()))
}

fn user_directory(dir: NSSearchPathDirectory, fallback: &str) -> PathBuf {
    autoreleasepool(|_| {
        let urls = NSFileManager::defaultManager()
            .URLsForDirectory_inDomains(dir, NSSearchPathDomainMask::UserDomainMask);
        urls.firstObject()
            .and_then(|u| u.path())
            .map(|p| PathBuf::from(p.to_string()))
            .unwrap_or_else(|| {
                PathBuf::from(objc2_foundation::NSHomeDirectory().to_string()).join(fallback)
            })
    })
}

/// The user's Downloads folder.
pub fn downloads_folder() -> PathBuf {
    user_directory(NSSearchPathDirectory::DownloadsDirectory, "Downloads")
}

/// The user's Desktop folder.
pub fn desktop_folder() -> PathBuf {
    user_directory(NSSearchPathDirectory::DesktopDirectory, "Desktop")
}

/// A new random UUID in upper-case canonical form.
pub(crate) fn new_uuid_string() -> String {
    autoreleasepool(|_| NSUUID::new().UUIDString().to_string())
}
