use super::*;
use std::path::PathBuf;

// Port of testRelativePathAndTransferIdSanitization.
#[test]
fn relative_path_and_transfer_id_sanitization() {
    assert!(id_is_wellformed("xfer-1234_ABCD"));
    assert!(id_is_wellformed(&"x".repeat(48)));
    assert!(!id_is_wellformed(""));
    assert!(!id_is_wellformed(&"x".repeat(49)));
    assert!(!id_is_wellformed("../escape"));
    assert!(!id_is_wellformed("a/b"));
    assert!(!id_is_wellformed("a.b"));

    assert_eq!(
        safe_rel_path("MyFolder/sub/file.txt", true),
        Some(vec!["MyFolder".into(), "sub".into(), "file.txt".into()])
    );
    assert_eq!(
        safe_rel_path("My%20Folder/caf%C3%A9.png", true),
        Some(vec!["My Folder".into(), "caf\u{e9}.png".into()])
    );
    let deep32: Vec<String> = (0..32).map(|i| format!("d{i}")).collect();
    assert_eq!(
        safe_rel_path(&deep32.join("/"), true).map(|v| v.len()),
        Some(32)
    );

    let deep33: Vec<String> = (0..33).map(|i| format!("d{i}")).collect();
    let deep33 = deep33.join("/");
    for bad in [
        "",
        "/",
        ".",
        "..",
        "../secret.txt",
        "a/../b.txt",
        "a/./b.txt",
        "%2e%2e/secret.txt",
        "/etc/passwd",
        "a//b.txt",
        "a/b/",
        "a\\b.txt",
        "C:file.txt",
        "a:b.txt",
        "bad%00.txt",
        "bad%0A.txt",
        deep33.as_str(),
    ] {
        assert_eq!(safe_rel_path(bad, true), None, "Should reject: {bad}");
    }
}

#[test]
fn relative_path_limits_and_decoding() {
    assert_eq!(safe_rel_path("%zz", true), None);
    assert_eq!(safe_rel_path("%FF", true), None);
    assert_eq!(safe_rel_path("a%20b", false), Some(vec!["a%20b".into()]));
    assert_eq!(safe_rel_path("del\u{7f}", false), None);
    assert_eq!(safe_rel_path("csi\u{9b}", false), None);
    let seg255 = "s".repeat(255);
    assert!(safe_rel_path(&seg255, false).is_some());
    assert_eq!(safe_rel_path(&"s".repeat(256), false), None);
    let long: Vec<String> = (0..5).map(|_| "x".repeat(205)).collect();
    assert_eq!(safe_rel_path(&long.join("/"), false), None);
}

#[test]
fn percent_decoding_rules() {
    assert_eq!(unescape_percent("%zz"), None);
    assert_eq!(unescape_percent("%"), None);
    assert_eq!(unescape_percent("%2"), None);
    assert_eq!(unescape_percent("a%20b").as_deref(), Some("a b"));
    assert_eq!(unescape_percent("%C3%A9").as_deref(), Some("\u{e9}"));
    assert_eq!(unescape_percent("%FF"), None);
    assert_eq!(unescape_percent("%00").as_deref(), Some("\0"));
    assert_eq!(unescape_percent("abc").as_deref(), Some("abc"));
}

#[test]
fn sanitize_filename_cases() {
    assert_eq!(tame_filename("report.pdf"), "report.pdf");
    let fits = format!("{}.jpg", "n".repeat(251));
    assert_eq!(tame_filename(&fits), fits);
    let long = tame_filename(&format!("{}.jpg", "\u{65e5}".repeat(200)));
    assert_eq!(long, format!("{}.jpg", "\u{65e5}".repeat(65)));
    assert_eq!(tame_filename(&"n".repeat(300)), "n".repeat(200));
    assert_eq!(tame_filename("a/b/c.txt"), "c.txt");
    assert_eq!(tame_filename("dir%2Fc.txt"), "c.txt");
    // macOS file URLs hand back the decomposed (NFD) form of the name; Linux keeps it.
    #[cfg(target_os = "macos")]
    assert_eq!(tame_filename("caf%C3%A9.txt"), "cafe\u{301}.txt");
    #[cfg(not(target_os = "macos"))]
    assert_eq!(tame_filename("caf%C3%A9.txt"), "caf\u{e9}.txt");
    assert_eq!(tame_filename("bad%zz.txt"), "bad%zz.txt");
    assert_eq!(tame_filename("a:b.txt"), "a_b.txt");
    assert_eq!(tame_filename("a%0Ab%09c%1B%7F.png"), "a_b_c__.png");
    assert_eq!(tame_filename("photo\r\n.jpg"), "photo__.jpg");
    assert_eq!(tame_filename("  spaced  "), "spaced");
    assert_eq!(tame_filename("/"), "_");
    // An absolute path ending in ".." or "." keeps that as its last component, which
    // then falls back to the timestamped name.
    assert!(tame_filename("/a/b/..").starts_with("file-"));
    assert!(tame_filename("/a/.").starts_with("file-"));
    assert!(tame_filename("   ").starts_with("file-"));
}

#[test]
fn last_path_component_follows_file_urls() {
    assert_eq!(file_url_last_path_component("/a/b/.."), "..");
    assert_eq!(file_url_last_path_component("/a/./"), ".");
    assert_eq!(file_url_last_path_component("a//b"), "b");
    assert_eq!(file_url_last_path_component("dir/"), "dir");
    assert_eq!(file_url_last_path_component("/"), "/");
    #[cfg(target_os = "macos")]
    let home = PathBuf::from(objc2_foundation::NSHomeDirectory().to_string());
    #[cfg(not(target_os = "macos"))]
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let home_name = home.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(file_url_last_path_component("~"), home_name);
    assert_eq!(file_url_last_path_component("~/x.txt"), "x.txt");
    let cwd = std::env::current_dir().unwrap();
    let cwd_name = cwd
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".into());
    assert_eq!(file_url_last_path_component(""), cwd_name);
    assert_eq!(file_url_last_path_component("."), cwd_name);
    assert_eq!(file_url_last_path_component("x/.."), cwd_name);
}

#[test]
fn path_extension_follows_file_urls() {
    let dir = Path::new("/tmp");
    for (name, ext) in [
        ("archive.tar.gz", "gz"),
        (".bashrc", ""),
        ("file.", ""),
        ("a b.t x", ""),
        (".a.b", "b"),
        ("..x", ""),
        ("noext", ""),
        ("photo.PNG", "PNG"),
        ("\u{540d}\u{524d}.txt", "txt"),
    ] {
        assert_eq!(file_url_path_extension(dir, name), ext, "{name}");
    }
}

#[test]
fn canonical_path_drops_private_prefix_and_symlinks() {
    #[cfg(target_os = "macos")]
    assert_eq!(resolve_canonical_path("/private/tmp"), "/tmp");
    let tmp = scratch_folder();
    let canonical = resolve_canonical_path(&tmp.to_string_lossy());
    assert!(!canonical.starts_with("/private/"), "{canonical}");
    assert!(!canonical.ends_with('/'));
    assert_eq!(resolve_canonical_path("/tmp/nonexistent-x/../y"), "/tmp/y");
}

#[test]
fn traversal_component_detection() {
    assert!(climbs_out("/a/../b"));
    assert!(climbs_out(".."));
    assert!(!climbs_out("/a/..b/c"));
    assert!(!climbs_out("/a/b"));
}

#[test]
fn uuid_strings_are_canonical() {
    let id = new_uuid_string();
    assert_eq!(id.len(), 36);
    assert_eq!(id, id.to_uppercase());
    assert_ne!(id, new_uuid_string());
}
