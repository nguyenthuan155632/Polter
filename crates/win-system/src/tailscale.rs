//! Finding `tailscale.exe` and running it without a console window.

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86};

/// Where to look for the CLI, in order: `POLTER_TAILSCALE` (a full path), the Tailscale
/// folder in Program Files (both views), then every folder on `PATH`.
pub fn candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(p) = std::env::var_os(format!(
        "{}_TAILSCALE",
        polter_brand::CLI_NAME.to_ascii_uppercase()
    )) {
        if !p.is_empty() {
            out.push(PathBuf::from(p));
        }
    }
    for id in [&FOLDERID_ProgramFiles, &FOLDERID_ProgramFilesX86] {
        if let Some(dir) = crate::paths::known_folder_path(id) {
            out.push(dir.join("Tailscale").join("tailscale.exe"));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            if !dir.as_os_str().is_empty() {
                out.push(dir.join("tailscale.exe"));
            }
        }
    }
    out
}

/// The first existing candidate.
pub fn find() -> Option<PathBuf> {
    find_in(&candidates())
}

/// The first of `paths` that is a file.
pub fn find_in(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find(|p| p.is_file()).cloned()
}

/// What a finished run gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOutput {
    /// Exit code, `None` when it was stopped for taking too long.
    pub code: Option<i32>,
    /// Standard output.
    pub stdout: Vec<u8>,
    /// Standard error.
    pub stderr: Vec<u8>,
}

/// Runs `exe` with `args` and no console window (`CREATE_NO_WINDOW`), no input, both outputs
/// captured. Stops it after `timeout`.
pub fn run_hidden(exe: &Path, args: &[&str], timeout: Duration) -> std::io::Result<RunOutput> {
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut b);
        }
        b
    });
    let err_thread = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_end(&mut b);
        }
        b
    });
    let start = Instant::now();
    let code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(RunOutput {
        code,
        stdout: out_thread.join().unwrap_or_default(),
        stderr: err_thread.join().unwrap_or_default(),
    })
}

/// Runs the Tailscale CLI with `args`; an error says when it is not installed.
pub fn run(args: &[&str], timeout: Duration) -> std::io::Result<RunOutput> {
    let exe = find().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Tailscale is not installed. Install Tailscale for Windows from tailscale.com.",
        )
    })?;
    run_hidden(&exe, args, timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd_exe() -> PathBuf {
        let root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\windows"));
        root.join("system32").join("cmd.exe")
    }

    #[test]
    fn finds_the_first_existing_candidate() {
        let dir = std::env::temp_dir().join("polter-ts-find");
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("tailscale.exe");
        std::fs::copy(cmd_exe(), &fake).unwrap();
        let list = vec![dir.join("missing").join("tailscale.exe"), fake.clone()];
        assert_eq!(find_in(&list), Some(fake.clone()));
        assert_eq!(find_in(&list[..1]), None);
        assert!(candidates()
            .iter()
            .any(|p| p.ends_with(r"Tailscale\tailscale.exe")));
        // A copy of cmd.exe stands in for the CLI: it runs hidden and its output is captured.
        let out = run_hidden(&fake, &["/c", "echo", "1.80.0"], Duration::from_secs(20)).unwrap();
        assert_eq!(out.code, Some(0));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "1.80.0");
        let out = run_hidden(&fake, &["/c", "exit", "3"], Duration::from_secs(20)).unwrap();
        assert_eq!(out.code, Some(3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slow_programs_are_stopped() {
        // `cmd /c pause` waits for a key; with no input it would end at once, so loop instead.
        let t = Instant::now();
        let out = run_hidden(
            &cmd_exe(),
            &["/c", "for /l %i in (1,0,2) do @rem"],
            Duration::from_millis(500),
        )
        .unwrap();
        assert_eq!(out.code, None);
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn missing_cli_is_reported() {
        if find().is_none() {
            let e = run(&["version"], Duration::from_secs(1)).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
            assert!(e.to_string().contains("Install Tailscale"));
        }
    }
}
