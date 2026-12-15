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
    assert!(!settings.exists());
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
        (&["wake", "a", "--broadcast"], 1, "", "Error: Missing IPv4 address after --broadcast.\n"),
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
