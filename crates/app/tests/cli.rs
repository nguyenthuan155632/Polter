//! Runs the built `polter` binary for CLI paths that finish before any local request: help and
//! argument errors. `POLTER_SETTINGS_PATH` points into a temp folder. Commands that would start
//! the app, contact the local port or send a packet are never run here (see the in-process
//! tests in `src/cli.rs`, which use a fake API).

mod common;

use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_polter");

fn run(settings: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .env("POLTER_SETTINGS_PATH", settings)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn help_variants_print_help_and_exit_zero() {
    let dir = common::temp_dir("cli-help");
    let settings = dir.join("settings.json");
    let expected = format!("{}\n", polter_app::cli::help_text());
    for flag in ["help", "--help", "-h"] {
        let output = run(&settings, &[flag]);
        assert_eq!(output.status.code(), Some(0), "{flag}");
        assert_eq!(text(&output.stdout), expected, "{flag}");
        assert!(output.stderr.is_empty(), "{flag}");
    }
    assert!(expected.starts_with("Polter - Remote desktop over Tailscale\n\nUsage:\n"));
    // Linux: the commands the macOS menu offers, and the `display` rows only where this
    // desktop (or the running host) offers virtual displays.
    #[cfg(target_os = "linux")]
    {
        assert!(expected.contains("\n  polter open <peer>  "));
        assert!(expected.contains("\n  polter status [--brief]  "));
        assert!(expected.contains("\n  polter url [--qr]  "));
        let offered = expected.contains("polter display add --width");
        assert_ne!(offered, expected.contains("polter display add|remove"));
    }
    #[cfg(not(target_os = "linux"))]
    assert!(!expected.contains("polter open"));
    assert!(!settings.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(target_os = "linux")]
#[test]
fn open_needs_one_peer_name() {
    let dir = common::temp_dir("cli-open");
    let settings = dir.join("settings.json");
    let cases: [(&[&str], i32, &str, &str); 4] = [
        (&["open"], 1, "", "Error: Usage: polter open <peer>\n"),
        (
            &["open", "a", "b"],
            1,
            "",
            "Error: Usage: polter open <peer>\n",
        ),
        (&["open", "-x"], 1, "", "Error: Usage: polter open <peer>\n"),
        (&["open", "--help"], 0, "Usage: polter open <peer>\n", ""),
    ];
    for (argv, code, stdout, stderr) in cases {
        let output = run(&settings, argv);
        assert_eq!(output.status.code(), Some(code), "{argv:?}");
        assert_eq!(text(&output.stdout), stdout, "{argv:?}");
        assert_eq!(text(&output.stderr), stderr, "{argv:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn usage_errors_exit_one_without_contacting_the_host() {
    let dir = common::temp_dir("cli-usage");
    let settings = dir.join("settings.json");
    let cases: [(&[&str], i32, &str, &str); 11] = [
        (&["display"], 1, "", "Error: Usage: polter display add --width W --height H [--hidpi] | remove\n"),
        (&["display", "spin"], 1, "", "Error: Unknown display subcommand: spin\n"),
        (&["direct"], 1, "", "Error: Usage: polter direct on [--port N] | off | rotate-token\n"),
        (&["direct", "maybe"], 1, "", "Error: Unknown direct subcommand: maybe\n"),
        (&["wake", "--help"], 0, "Usage: polter wake <peer|mac> [--broadcast <ip>]\n", ""),
        (&["wake"], 1, "", "Error: Usage: polter wake <peer|mac> [--broadcast <ip>]\n"),
        (&["wake", "a", "--broadcast"], 1, "", "Error: --broadcast needs an IPv4 address.\n"),
        (&["wake", "-x"], 1, "", "Error: Unknown flag: -x\n"),
        (&["wake", "a", "b"], 1, "", "Error: Unexpected argument: b\n"),
        (&["wake", "a", "--broadcast", "127.0.0.1"], 1, "", "Error: Invalid broadcast IPv4 address: 127.0.0.1\n"),
        (&["wake", "Nobody"], 1, "", "Error: No cached MAC address found for 'Nobody'. Run `polter status` while the peer is online first, or pass a MAC address (XX:XX:XX:XX:XX:XX).\n"),
    ];
    for (argv, code, stdout, stderr) in cases {
        let output = run(&settings, argv);
        assert_eq!(output.status.code(), Some(code), "{argv:?}");
        assert_eq!(text(&output.stdout), stdout, "{argv:?}");
        assert_eq!(text(&output.stderr), stderr, "{argv:?}");
    }
    assert!(!settings.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(target_os = "linux")]
#[test]
fn autostart_without_a_choice_reports_the_user_service_state() {
    let dir = common::temp_dir("cli-autostart");
    let settings = dir.join("settings.json");
    let config = dir.join("config");
    let state = || {
        let output = Command::new(BIN)
            .arg("autostart")
            .env("POLTER_SETTINGS_PATH", &settings)
            .env("XDG_CONFIG_HOME", &config)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stderr.is_empty());
        text(&output.stdout)
    };
    assert_eq!(
        state(),
        "Start at sign-in is off. Usage: polter autostart on|off\n"
    );
    let wants = config.join("systemd/user/graphical-session.target.wants");
    std::fs::create_dir_all(&wants).unwrap();
    std::fs::write(wants.join("polter.service"), "").unwrap();
    assert_eq!(
        state(),
        "Start at sign-in is on. Usage: polter autostart on|off\n"
    );
    assert!(!settings.exists());
    let _ = std::fs::remove_dir_all(dir);
}
