//! The settings file in `%APPDATA%\Polter`: replaced atomically and readable by the current
//! user only, because it holds the direct-mode token.
//!
//! A write goes to a new file in the same folder (created with a protected DACL that grants the
//! user alone full control), is flushed to disk, then renamed over the old file with
//! `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`. A crash leaves either the
//! old or the new file, never a mix. The folder gets the same user-only DACL, inherited by
//! files created in it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{
    CloseHandle, LocalFree, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenUser, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, FlushFileBuffers, MoveFileExW, WriteFile, CREATE_NEW,
    FILE_ATTRIBUTE_NORMAL, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::paths::long_path;
use crate::wide::{from_wide_ptr, to_wide};

static LOCK: Mutex<()> = Mutex::new(());

/// `%APPDATA%\Polter`.
pub fn settings_dir() -> PathBuf {
    crate::paths::roaming_app_data().join(polter_brand::SETTINGS_DIR_NAME)
}

/// The settings file: `<CLI>_SETTINGS_PATH` when set and not empty, else
/// `%APPDATA%\Polter\settings.json`.
pub fn default_path() -> PathBuf {
    let var = format!(
        "{}_SETTINGS_PATH",
        polter_brand::CLI_NAME.to_ascii_uppercase()
    );
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => settings_dir().join("settings.json"),
    }
}

/// The current user's SID as text (`S-1-5-21-...`).
pub fn user_sid() -> std::io::Result<String> {
    // SAFETY: the token is closed; the buffer is sized by the first call and holds the SID the
    // TOKEN_USER points to; the string from ConvertSidToStringSidW is freed with LocalFree.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut len = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let ok = GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len);
        CloseHandle(token);
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let s = from_wide_ptr(text);
        LocalFree(text as _);
        Ok(s)
    }
}

/// A security descriptor that only the current user may use, freed on drop.
struct PrivateDescriptor(PSECURITY_DESCRIPTOR);

impl PrivateDescriptor {
    /// `inherit` makes the entry apply to files and folders created inside (for folders).
    fn new(inherit: bool) -> std::io::Result<PrivateDescriptor> {
        let sid = user_sid()?;
        let flags = if inherit { "OICI" } else { "" };
        // Protected DACL (P): nothing inherited from the parent; one entry, full access (FA).
        let sddl = to_wide(format!("D:P(A;{flags};FA;;;{sid})"));
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated; the descriptor is freed in Drop.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(PrivateDescriptor(sd))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for PrivateDescriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(self.0 as _) };
    }
}

/// Creates `dir` (and its parents) when missing; the last folder gets the user-only DACL.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let sd = PrivateDescriptor::new(true)?;
    let sa = sd.attributes();
    let w = long_path(dir);
    // SAFETY: `w` is NUL-terminated and `sa` points to a live descriptor.
    if unsafe { CreateDirectoryW(w.as_ptr(), &sa) } == 0 {
        let e = std::io::Error::last_os_error();
        if !dir.is_dir() {
            return Err(e);
        }
    }
    Ok(())
}

/// Writes `bytes` to `path` atomically, readable by the current user only.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    create_private_dir(dir)?;
    let mut id = [0u8; 6];
    crate::random::fill_random(&mut id);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = dir.join(format!(
        ".{name}.{}.tmp",
        id.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let sd = PrivateDescriptor::new(false)?;
    let sa = sd.attributes();
    let wt = long_path(&temp);
    // SAFETY: `wt` is NUL-terminated, `sa` is live; the handle is closed on every path below.
    let handle = unsafe {
        CreateFileW(
            wt.as_ptr(),
            GENERIC_WRITE,
            0,
            &sa,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let result = (|| {
        let mut done = 0usize;
        while done < bytes.len() {
            let chunk = (bytes.len() - done).min(1 << 30) as u32;
            let mut wrote = 0u32;
            // SAFETY: the slice from `done` holds at least `chunk` bytes.
            if unsafe {
                WriteFile(
                    handle,
                    bytes[done..].as_ptr(),
                    chunk,
                    &mut wrote,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            done += wrote as usize;
        }
        // SAFETY: our open handle.
        if unsafe { FlushFileBuffers(handle) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    })();
    // SAFETY: closed once.
    unsafe { CloseHandle(handle) };
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    let wp = long_path(path);
    // Another program (a virus scanner, a backup tool) may hold the old file open for a moment;
    // the rename is retried for about a second before giving up.
    for attempt in 0..50u64 {
        // SAFETY: both strings are NUL-terminated.
        let moved = unsafe {
            MoveFileExW(
                wt.as_ptr(),
                wp.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if moved != 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        // ERROR_ACCESS_DENIED and ERROR_SHARING_VIOLATION are what a held file gives.
        if attempt == 49 || !matches!(e.raw_os_error(), Some(5) | Some(32)) {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        std::thread::sleep(std::time::Duration::from_millis(5 + attempt.min(20)));
    }
    Ok(())
}

/// The DACL of `path` in SDDL form (`D:P(A;;FA;;;S-1-5-21-...)`), for diagnostics.
pub fn dacl_sddl(path: &Path) -> Option<String> {
    use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
    let w = long_path(path);
    // SAFETY: the descriptor and the string are allocated by the system and freed here.
    unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let rc = GetNamedSecurityInfoW(
            w.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd,
        );
        if rc != 0 || sd.is_null() {
            return None;
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut text,
            std::ptr::null_mut(),
        );
        LocalFree(sd as _);
        if ok == 0 {
            return None;
        }
        let s = from_wide_ptr(text);
        LocalFree(text as _);
        Some(s)
    }
}

/// Whether only the current user (and the operating system itself, `SYSTEM`) may open `path`:
/// every allow entry of its DACL names one of the two, and one names the user.
pub fn is_user_only(path: &Path) -> bool {
    let (Ok(me), Some(sddl)) = (user_sid(), dacl_sddl(path)) else {
        return false;
    };
    dacl_is_user_only(&sddl, &me)
}

/// [`is_user_only`] on the SDDL text of a DACL.
pub fn dacl_is_user_only(sddl: &str, user: &str) -> bool {
    let Some(body) = sddl.strip_prefix("D:") else {
        return false;
    };
    let mut user_allowed = false;
    for ace in body.split('(').skip(1) {
        let ace = ace.trim_end_matches(')');
        let fields: Vec<&str> = ace.split(';').collect();
        if fields.len() < 6 {
            return false;
        }
        let (kind, sid) = (fields[0], fields[5]);
        if kind != "A" {
            continue;
        }
        if sid.eq_ignore_ascii_case(user) {
            user_allowed = true;
        } else if sid != "SY" {
            return false;
        }
    }
    user_allowed
}

/// A settings file: whole-file reads and atomic, private writes, serialized in the process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsFile {
    path: PathBuf,
}

impl Default for SettingsFile {
    fn default() -> Self {
        Self::new(default_path())
    }
}

impl SettingsFile {
    /// The file at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        SettingsFile { path: path.into() }
    }

    /// Its path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The contents; empty when the file does not exist.
    pub fn read(&self) -> std::io::Result<Vec<u8>> {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        read_or_empty(&self.path)
    }

    /// Replaces the contents.
    pub fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        write_private_atomic(&self.path, bytes)
    }

    /// Reads, changes and writes back under the lock, so concurrent updates are not lost.
    pub fn update(&self, change: impl FnOnce(Vec<u8>) -> Vec<u8>) -> std::io::Result<()> {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let next = change(read_or_empty(&self.path)?);
        write_private_atomic(&self.path, &next)
    }
}

fn read_or_empty(path: &Path) -> std::io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(b) => Ok(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let mut id = [0u8; 6];
        crate::random::fill_random(&mut id);
        std::env::temp_dir().join(format!(
            "polter-settings-{}",
            id.iter().map(|b| format!("{b:02x}")).collect::<String>()
        ))
    }

    #[test]
    fn dacl_rules() {
        let u = "S-1-5-21-1-2-3-1001";
        assert!(dacl_is_user_only("D:P(A;;FA;;;S-1-5-21-1-2-3-1001)", u));
        assert!(dacl_is_user_only(
            "D:(A;;FA;;;SY)(A;;FA;;;S-1-5-21-1-2-3-1001)",
            u
        ));
        assert!(!dacl_is_user_only("D:(A;;FA;;;SY)", u));
        assert!(!dacl_is_user_only(
            "D:P(A;;FA;;;S-1-5-21-1-2-3-1001)(A;;FR;;;WD)",
            u
        ));
        assert!(!dacl_is_user_only(
            "D:(A;;FA;;;S-1-5-21-1-2-3-1001)(A;OICIID;FA;;;BA)",
            u
        ));
        assert!(!dacl_is_user_only("D:NO_ACCESS_CONTROL", u));
        assert!(!dacl_is_user_only("", u));
    }

    #[test]
    fn location_is_appdata_polter() {
        let d = settings_dir();
        assert!(d.ends_with("Polter"), "{d:?}");
        assert!(d.is_absolute());
        assert!(user_sid().unwrap().starts_with("S-1-"));
    }

    #[test]
    fn atomic_private_writes_and_concurrent_updates() {
        let dir = temp_dir().join("Polter");
        let file = SettingsFile::new(dir.join("settings.json"));
        assert!(file.read().unwrap().is_empty());
        file.write(br#"{"a":1}"#).unwrap();
        assert_eq!(file.read().unwrap(), br#"{"a":1}"#);
        file.write(br#"{"a":2,"token":"secret"}"#).unwrap();
        assert_eq!(file.read().unwrap(), br#"{"a":2,"token":"secret"}"#);
        let sid = user_sid().unwrap();
        // A file made the ordinary way is open to others, so the check below means something.
        std::fs::write(dir.join("plain.txt"), b"x").unwrap();
        eprintln!(
            "plain file DACL {:?}, settings DACL {:?}",
            dacl_sddl(&dir.join("plain.txt")),
            dacl_sddl(file.path())
        );
        assert!(
            !is_user_only(&dir.join("plain.txt")),
            "plain file DACL {:?}",
            dacl_sddl(&dir.join("plain.txt"))
        );
        std::fs::remove_file(dir.join("plain.txt")).unwrap();
        assert!(
            is_user_only(file.path()),
            "settings file DACL {:?} (user {sid})",
            dacl_sddl(file.path())
        );
        assert!(
            is_user_only(&dir),
            "settings folder DACL {:?}",
            dacl_sddl(&dir)
        );
        file.write(b"0").unwrap();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let f = file.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        f.update(|old| {
                            let n: u32 = String::from_utf8(old)
                                .ok()
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            (n + 1).to_string().into_bytes()
                        })
                        .unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let n: u32 = String::from_utf8(file.read().unwrap())
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(n, 200, "no update may be lost");
        // No temporary files are left behind.
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        let big = vec![b'x'; 3 << 20];
        file.write(&big).unwrap();
        assert_eq!(file.read().unwrap().len(), big.len());
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn reader_never_sees_a_partial_file() {
        let dir = temp_dir();
        let file = SettingsFile::new(dir.join("s.json"));
        let a = vec![b'a'; 200_000];
        let b = vec![b'b'; 300_000];
        file.write(&a).unwrap();
        let path = file.path().to_path_buf();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s2 = stop.clone();
        let (a2, b2) = (a.clone(), b.clone());
        let reader = std::thread::spawn(move || {
            let mut reads = 0;
            while !s2.load(std::sync::atomic::Ordering::SeqCst) {
                if let Ok(got) = std::fs::read(&path) {
                    assert!(
                        got == a2 || got == b2,
                        "partial read of {} bytes",
                        got.len()
                    );
                    reads += 1;
                }
                // Readers hold the file briefly; one that never lets go would block any replace.
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            reads
        });
        for i in 0..40 {
            write_private_atomic(file.path(), if i % 2 == 0 { &b } else { &a }).unwrap();
        }
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(reader.join().unwrap() > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
