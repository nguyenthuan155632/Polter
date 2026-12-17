use super::*;
use crate::paths::{new_uuid_string, scratch_folder};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(
            self.0.join("ReadOnly"),
            std::fs::Permissions::from_mode(0o755),
        );
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn file_url_string(path: &Path) -> String {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
        .absoluteString()
        .unwrap()
        .to_string()
}

// Port of testParseLocalDirectoryURLHandlesPercentEncodingUnicodeSchemesAndPermissions.
#[test]
fn parse_local_directory_url_handles_encoding_schemes_and_permissions() {
    let root = scratch_folder().join(format!("polter-ax-url-{}", new_uuid_string()));
    let _c = Cleanup(root.clone());
    let cjk = root.join("Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55} \u{65e5}\u{672c}\u{8a9e}");
    let regular = root.join("readme.txt");
    let no_writes = root.join("ReadOnly");
    let bundle_dir = root.join("Fake.app");
    std::fs::create_dir_all(&cjk).unwrap();
    std::fs::create_dir_all(&no_writes).unwrap();
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::write(&regular, b"hi").unwrap();
    std::fs::set_permissions(&no_writes, std::fs::Permissions::from_mode(0o555)).unwrap();

    let canonical = PathBuf::from(resolve_canonical_path(&cjk.to_string_lossy()));

    let with_slash = file_url_string(&cjk);
    assert!(with_slash.starts_with("file:///"));
    assert_eq!(
        folder_from_file_url(&with_slash, false),
        Some(canonical.clone())
    );
    let no_slash = with_slash
        .strip_suffix('/')
        .unwrap_or(&with_slash)
        .to_string();
    assert_eq!(
        folder_from_file_url(&no_slash, false),
        Some(canonical.clone())
    );

    let localhost = no_slash.replacen("file:///", "file://localhost/", 1);
    assert_eq!(
        folder_from_file_url(&localhost, false),
        Some(canonical.clone())
    );
    let remote = no_slash.replacen("file:///", "file://evil.example.com/", 1);
    assert_eq!(folder_from_file_url(&remote, false), None);

    let url = NSURL::fileURLWithPath(&NSString::from_str(&cjk.to_string_lossy()));
    assert_eq!(
        parse_local_directory_url_attribute(Some(&AttrValue::Url(url)), false),
        Some(canonical.clone())
    );
    assert_eq!(
        parse_local_directory_url_attribute(Some(&AttrValue::Text(with_slash.clone())), false),
        Some(canonical.clone())
    );
    assert_eq!(parse_local_directory_url_attribute(None, false), None);
    assert_eq!(
        parse_local_directory_url_attribute(Some(&AttrValue::Other), false),
        None
    );

    for bad in [
        "",
        "   \n  ",
        "https://example.com/folder",
        "http://localhost/tmp",
        "smb://server/share",
        "afp://server/share",
        "javascript:alert(1)",
    ] {
        assert_eq!(folder_from_file_url(bad, false), None, "{bad:?}");
    }
    assert_eq!(folder_from_file_url(&cjk.to_string_lossy(), false), None);

    assert_eq!(
        folder_from_file_url(&file_url_string(&regular), false),
        None
    );
    assert_eq!(
        folder_from_file_url(&file_url_string(&root.join("MissingDir")), false),
        None
    );

    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        assert_eq!(
            folder_from_file_url(&file_url_string(&no_writes), false),
            None
        );
    }

    assert_eq!(
        folder_from_file_url(&file_url_string(&bundle_dir), true),
        None
    );
    assert!(folder_from_file_url(&file_url_string(&bundle_dir), false).is_some());
}

// Port of testDropTargetResultJSONObjectAndEquality.
#[test]
fn drop_target_result_json_and_equality() {
    let folder = DropTargetResult::with_path(
        "folder",
        "Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55}",
        "/tmp/Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55}",
    );
    assert_eq!(folder.paste_keys, "\u{2318}V");
    assert_eq!(
        folder.to_json(),
        "{\"kind\":\"folder\",\"label\":\"Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55}\",\"pasteShortcut\":\"\u{2318}V\",\"path\":\"\\/tmp\\/Drop Test \u{6d4b}\u{8bd5}\u{76ee}\u{5f55}\"}"
    );
    let desktop = DropTargetResult::new("desktop", "Desktop");
    assert_eq!(
        desktop.to_json(),
        "{\"kind\":\"desktop\",\"label\":\"Desktop\",\"pasteShortcut\":\"\u{2318}V\"}"
    );
    assert!(desktop.path.is_none());
    let app = DropTargetResult::new("app", "TextEdit");
    assert_eq!(app, DropTargetResult::new("app", "TextEdit"));
    assert_ne!(app, desktop);
}

#[derive(Default)]
struct Recorder {
    order: Vec<&'static str>,
    activated: Vec<i32>,
    pastes: usize,
    polls: usize,
    frontmost: Vec<Option<i32>>,
    fixed_front: Option<i32>,
}

impl PasteHooks for Recorder {
    fn activate(&mut self, pid: i32) {
        self.order.push("activate");
        self.activated.push(pid);
    }
    fn send_click(&mut self) -> bool {
        self.order.push("click");
        true
    }
    fn front_pid(&mut self) -> Option<i32> {
        self.polls += 1;
        if self.frontmost.is_empty() {
            self.fixed_front
        } else {
            let v = self.frontmost[0];
            if self.frontmost.len() > 1 {
                self.frontmost.remove(0);
            }
            v
        }
    }
    fn send_paste_keys(&mut self) -> bool {
        self.pastes += 1;
        true
    }
}

// Port of testPasteAtAbortsWhenTargetActivationFailsOrMismatches.
#[test]
fn paste_aborts_when_target_activation_fails_or_mismatches() {
    let mut r = Recorder {
        fixed_front: Some(9999),
        ..Default::default()
    };
    assert!(!paste_when_front(Some(4242), &mut r, 0.03, 5, 5));
    assert_eq!(r.order, ["click", "activate"]);
    assert_eq!(r.activated, [4242]);
    assert_eq!(r.pastes, 0);

    let mut r = Recorder {
        frontmost: vec![Some(1111), Some(1111), Some(4242)],
        ..Default::default()
    };
    assert!(paste_when_front(Some(4242), &mut r, 0.10, 5, 5));
    assert_eq!(r.activated.len(), 1);
    assert_eq!(r.pastes, 1);

    let mut r = Recorder {
        fixed_front: Some(4242),
        ..Default::default()
    };
    assert!(paste_when_front(Some(4242), &mut r, 0.05, 0, 5));
    assert!(r.activated.is_empty());
    assert_eq!(r.pastes, 1);

    let mut r = Recorder {
        fixed_front: Some(1234),
        ..Default::default()
    };
    assert!(!paste_when_front(None, &mut r, 0.05, 0, 5));
    assert!(r.activated.is_empty());
    assert!(r.order.is_empty());
    assert_eq!(r.pastes, 0);
}

// Port of testPostCommandVPasteEventsAllocatesAllFourBeforePosting.
#[test]
fn post_command_v_allocates_all_four_before_posting() {
    let mut created = 0;
    let mut posted = 0;
    let ok = send_cmd_v(
        &mut |key, down| {
            created += 1;
            if created == 4 {
                return None;
            }
            CGEvent::new_keyboard_event(None, key, down)
        },
        &mut |_| posted += 1,
        0,
    );
    assert!(!ok);
    assert_eq!(posted, 0);

    let mut types = Vec::new();
    let ok = send_cmd_v(
        &mut |key, down| CGEvent::new_keyboard_event(None, key, down),
        &mut |e| types.push(CGEvent::r#type(Some(e))),
        0,
    );
    assert!(ok);
    assert_eq!(
        types,
        [
            CGEventType::FlagsChanged,
            CGEventType::KeyDown,
            CGEventType::KeyUp,
            CGEventType::FlagsChanged
        ]
    );
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
}

fn win(pid: i32, owner: &str, r: CGRect) -> WindowInfo {
    WindowInfo {
        owner_pid: Some(pid),
        layer: Some(0),
        alpha: Some(1.0),
        bounds: Some(r),
        owner_name: Some(owner.to_string()),
        number: Some(77),
        title: None,
        on_screen: true,
    }
}

#[test]
fn window_list_decision_table() {
    let p = CGPoint::new(50.0, 50.0);
    let full = rect(0.0, 0.0, 100.0, 100.0);
    let me = 10;
    assert_eq!(window_hit(&[], p, me), WindowHit::Nothing);
    let own = win(me, "Polter", full);
    let menu = WindowInfo {
        layer: Some(25),
        ..win(1, "Menu", full)
    };
    let clear = WindowInfo {
        alpha: Some(0.01),
        ..win(2, "Clear", full)
    };
    let tiny = win(3, "Tiny", rect(49.0, 49.0, 1.5, 10.0));
    let elsewhere = win(4, "Far", rect(200.0, 200.0, 10.0, 10.0));
    let dock = win(5, "Dock", full);
    let blank = win(6, "  ", full);
    let no_layer = WindowInfo {
        layer: None,
        ..win(7, "NoLayer", full)
    };
    let finder = win(8, " Finder ", full);
    let text = win(9, "TextEdit", full);
    let list = vec![
        own.clone(),
        menu,
        clear,
        tiny,
        elsewhere,
        dock,
        blank,
        no_layer,
        finder.clone(),
        text.clone(),
    ];
    assert_eq!(
        window_hit(&list, p, me),
        WindowHit::Finder {
            win_number: 77,
            bounds: full
        }
    );
    assert_eq!(
        window_hit(&[text.clone(), finder], p, me),
        WindowHit::App("TextEdit".into())
    );
    // Edges: max edges are outside.
    assert_eq!(
        window_hit(std::slice::from_ref(&text), CGPoint::new(100.0, 50.0), me),
        WindowHit::Nothing
    );
    assert_eq!(
        window_hit(std::slice::from_ref(&text), CGPoint::new(0.0, 0.0), me),
        WindowHit::App("TextEdit".into())
    );
    // A missing pid is a candidate for probing but not for the paste target.
    let no_pid = WindowInfo {
        owner_pid: None,
        ..text
    };
    assert!(is_candidate_window(&no_pid, p, me, false));
    assert!(!is_candidate_window(&no_pid, p, me, true));
    assert!(!is_candidate_window(&own, p, me, true));
}

#[test]
fn hit_app_classification() {
    assert_eq!(classify_hit_app(0, 1, "X", "x"), HitApp::Fallback);
    assert_eq!(classify_hit_app(5, 5, "X", "x"), HitApp::Fallback);
    assert_eq!(classify_hit_app(2, 1, "Dock", ""), HitApp::Fallback);
    assert_eq!(
        classify_hit_app(2, 1, "", "com.apple.Spotlight"),
        HitApp::Fallback
    );
    assert_eq!(
        classify_hit_app(2, 1, "", "com.apple.finder"),
        HitApp::Finder
    );
    assert_eq!(classify_hit_app(2, 1, "Finder", ""), HitApp::Finder);
    assert_eq!(
        classify_hit_app(2, 1, "", "com.example.app"),
        HitApp::App("com.example.app".into())
    );
    assert_eq!(
        classify_hit_app(2, 1, "Notes", "x"),
        HitApp::App("Notes".into())
    );
    assert_eq!(classify_hit_app(2, 1, "", ""), HitApp::Fallback);
}

#[test]
fn screen_point_clamps_and_handles_empty_bounds() {
    let b = rect(-1920.0, -180.0, 1920.0, 1080.0);
    let p = screen_point_in_bounds(0.5, 2.0, b);
    assert_eq!((p.x, p.y), (-960.0, 900.0));
    let p = screen_point_in_bounds(-1.0, 0.0, b);
    assert_eq!((p.x, p.y), (-1920.0, -180.0));
    let p = screen_point_in_bounds(0.5, 0.5, rect(0.0, 0.0, 0.0, 10.0));
    assert_eq!((p.x, p.y), (0.0, 0.0));
}

#[test]
fn finder_script_helpers() {
    assert_eq!(
        finder_script_arguments(42, rect(10.4, 20.5, 100.0, 50.2)),
        ["42", "10", "21", "110", "71"]
    );
    assert_eq!(
        clean_finder_path(" /Users/me/Docs/\n").as_deref(),
        Some("/Users/me/Docs")
    );
    assert_eq!(clean_finder_path("/").as_deref(), Some("/"));
    assert_eq!(clean_finder_path(" \n"), None);
}

#[test]
fn folder_label_is_last_component() {
    let r = folder_hit(Path::new("/tmp/My Folder"));
    assert_eq!(r.kind, "folder");
    assert_eq!(r.label, "My Folder");
    assert_eq!(r.path.as_deref(), Some("/tmp/My Folder"));
}
