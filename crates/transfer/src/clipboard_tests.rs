use super::*;
use objc2_foundation::NSData;
use std::cell::RefCell as StdRefCell;

struct Fixture {
    sync: ClipboardSync,
    pb: Retained<NSPasteboard>,
    events: Rc<StdRefCell<Vec<String>>>,
    dir: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        release_pasteboard(&self.pb);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn fixture() -> Fixture {
    let dir =
        paths::scratch_folder().join(format!("polter-clip-test-{}", paths::new_uuid_string()));
    let transfer = PlatformTransfer::with_clipboard_dir(dir.clone());
    let pb = unique_pasteboard();
    let sync = ClipboardSync::with_pasteboard(transfer, pb.clone());
    let events = Rc::new(StdRefCell::new(Vec::new()));
    let e = events.clone();
    sync.set_on_clipboard_event(Some(Box::new(move |json| {
        e.borrow_mut().push(json.to_string())
    })));
    Fixture {
        sync,
        pb,
        events,
        dir,
    }
}

// Port of testPollEmitsClipboardRichForImagePasteboard.
#[test]
fn poll_emits_clipboard_rich_for_image_pasteboard() {
    let f = fixture();
    f.pb.clearContents();
    let png = NSData::with_bytes(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
    // SAFETY: immutable AppKit constant.
    assert!(f
        .pb
        .setData_forType(Some(&png), unsafe { NSPasteboardTypePNG }));
    f.sync.check_pasteboard();
    assert_eq!(*f.events.borrow(), vec!["{\"type\":\"clipboard-rich\"}"]);
}

// Port of testPollEmitsClipboardRichForHtmlWithImageAndFallbackText.
#[test]
fn poll_emits_clipboard_rich_for_html_with_image_and_fallback_text() {
    let f = fixture();
    f.pb.clearContents();
    let html = "hello<b>rich</b><img src=\"data:image/png;base64,iVBORw0KGgo=\">";
    assert!(f
        .pb
        .setString_forType(&NSString::from_str(html), html_type()));
    assert!(f
        .pb
        .setString_forType(&NSString::from_str("hellorich"), string_type()));
    f.sync.check_pasteboard();
    let events = f.events.borrow();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0], "{\"type\":\"clipboard-rich\"}");
    assert!(!events[0].contains("\"text\""));
}

// Port of testPollEmitsClipboardTextForPlainHtmlWithoutMedia.
#[test]
fn poll_emits_clipboard_text_for_plain_html_without_media() {
    let f = fixture();
    f.pb.clearContents();
    assert!(f
        .pb
        .setString_forType(&NSString::from_str("<b>hello</b>"), html_type()));
    assert!(f
        .pb
        .setString_forType(&NSString::from_str("hello"), string_type()));
    f.sync.check_pasteboard();
    assert_eq!(
        *f.events.borrow(),
        vec!["{\"type\":\"clipboard-text\",\"text\":\"hello\"}"]
    );
}

// Port of testSetClipboardContentPreservesHtmlAndTextViaController (pasteboard half).
#[test]
fn set_clipboard_content_preserves_html_and_text_without_event() {
    let f = fixture();
    let html = "hello<b>rich</b><img src=\"data:image/png;base64,iVBORw0KGgo=\">";
    f.sync
        .set_clipboard_content(Some("hellorich"), Some(html))
        .unwrap();
    assert_eq!(
        f.pb.stringForType(html_type())
            .map(|s| s.to_string())
            .as_deref(),
        Some(html)
    );
    assert_eq!(f.sync.clipboard_text(), "hellorich");
    f.sync.check_pasteboard();
    assert!(f.events.borrow().is_empty());
}

#[test]
fn set_clipboard_content_limits_and_empty_text() {
    let f = fixture();
    let big = "x".repeat(CLIPBOARD_TEXT_LIMIT + 1);
    let err = f.sync.set_clipboard_content(Some(&big), None).unwrap_err();
    assert_eq!(
        err,
        TransferError::new("Clipboard content is larger than 2 MB.", 413)
    );
    let half = "y".repeat(CLIPBOARD_TEXT_LIMIT / 2 + 1);
    assert_eq!(
        f.sync
            .set_clipboard_content(Some(&half), Some(&half))
            .unwrap_err()
            .status,
        413
    );
    f.sync.put_text("").unwrap();
    let types: Vec<String> =
        f.pb.types()
            .map(|a| a.iter().map(|t| t.to_string()).collect())
            .unwrap_or_default();
    assert!(types.contains(&string_type().to_string()));
    f.sync
        .set_clipboard_content(Some(""), Some("<i>x</i>"))
        .unwrap();
    assert_eq!(f.sync.clipboard_text(), "");
    assert!(f.pb.stringForType(html_type()).is_some());
}

#[test]
fn poll_reports_large_text_for_fetch_and_ignores_unchanged() {
    let f = fixture();
    f.pb.clearContents();
    let text = "z".repeat(MAX_INLINE_EVENT_TEXT_BYTES + 1);
    f.pb.setString_forType(&NSString::from_str(&text), string_type());
    f.sync.check_pasteboard();
    f.sync.check_pasteboard();
    assert_eq!(
        *f.events.borrow(),
        vec!["{\"type\":\"clipboard-text\",\"fetch\":true}"]
    );
    assert_eq!(f.sync.clipboard_text(), text);
}

#[test]
fn poll_reports_copied_file_with_download_token() {
    let f = fixture();
    std::fs::create_dir_all(&f.dir).unwrap();
    let file = f.dir.join("report.txt");
    std::fs::write(&file, b"12345").unwrap();
    f.pb.clearContents();
    let url = NSURL::fileURLWithPath(&NSString::from_str(&file.to_string_lossy()));
    f.pb.writeObjects(&NSArray::from_slice(&[
        ProtocolObject::from_ref(&*url) as &ProtocolObject<dyn NSPasteboardWriting>
    ]));
    f.sync.check_pasteboard();
    let events = f.events.borrow();
    assert_eq!(events.len(), 1);
    assert!(events[0].starts_with(
        "{\"type\":\"clipboard-file\",\"name\":\"report.txt\",\"size\":5,\"token\":\""
    ));
    let token = &events[0][events[0].len() - 38..events[0].len() - 2];
    let entry = f.sync.download(token).unwrap();
    assert_eq!(entry.name, "report.txt");
    assert_eq!(entry.size, 5);
    assert_eq!(f.sync.downloads().get(token), Some(entry));
}

#[test]
fn set_clipboard_files_writes_urls_and_inline_image() {
    let f = fixture();
    std::fs::create_dir_all(f.dir.join("t")).unwrap();
    std::fs::write(f.dir.join("t/a.txt"), b"a").unwrap();
    std::fs::write(f.dir.join("t/b.txt"), b"b").unwrap();
    f.sync
        .set_clipboard_files(&["t/a.txt".into(), "t/b.txt".into(), "../x".into()])
        .unwrap();
    let classes = NSArray::from_slice(&[NSURL::class()]);
    // SAFETY: class array of NSURL, no options.
    let objs = unsafe { f.pb.readObjectsForClasses_options(&classes, None) }.unwrap();
    let names: Vec<String> = objs
        .iter()
        .filter_map(|o| {
            o.downcast_ref::<NSURL>()
                .and_then(|u| u.lastPathComponent())
        })
        .map(|s| s.to_string())
        .collect();
    assert_eq!(names, ["a.txt", "b.txt"]);
    f.sync.check_pasteboard();
    assert!(f.events.borrow().is_empty());

    // A single image that does not decode is written as a plain file URL.
    std::fs::write(f.dir.join("t/broken.png"), b"not a png").unwrap();
    f.sync
        .set_clipboard_files(&["t/broken.png".into()])
        .unwrap();
    // SAFETY: immutable AppKit constant.
    let png = f.pb.dataForType(unsafe { NSPasteboardTypePNG });
    assert!(png.is_none());

    assert_eq!(
        f.sync.set_clipboard_files(&["missing".into()]).unwrap_err(),
        TransferError::new("None of the clipboard files are usable.", 400)
    );
}

#[test]
fn html_media_detection() {
    assert!(markup_embeds_media("<IMG src=x>"));
    assert!(markup_embeds_media("<svg>"));
    assert!(markup_embeds_media("<picture"));
    assert!(markup_embeds_media("x<canvas id=1>"));
    assert!(markup_embeds_media("<video/>"));
    assert!(markup_embeds_media("<object data=x>"));
    assert!(markup_embeds_media("url(DATA:IMAGE/png;base64,)"));
    assert!(!markup_embeds_media("<b>hello</b>"));
    assert!(!markup_embeds_media("<imgx>"));
    assert!(!markup_embeds_media("<image>"));
    assert!(!markup_embeds_media("< img>"));
    assert!(!markup_embeds_media("<svg_x>"));
    assert!(markup_embeds_media("<svg-x>"));
}

#[test]
fn download_registry_keeps_eight_newest() {
    let reg = DownloadRegistry::default();
    for i in 0..10 {
        reg.insert(
            format!("t{i}"),
            OutboundFile {
                path: PathBuf::from("/tmp/x"),
                name: format!("n{i}"),
                size: i,
            },
        );
    }
    assert!(reg.get("t0").is_none());
    assert!(reg.get("t1").is_none());
    assert_eq!(reg.get("t2").unwrap().name, "n2");
    assert_eq!(reg.get("t9").unwrap().size, 9);
}

#[test]
fn event_json() {
    assert_eq!(
        ClipboardEvent::File {
            name: "a/b \"c\".txt".into(),
            size: 12,
            token: "T".into()
        }
        .to_json(),
        "{\"type\":\"clipboard-file\",\"name\":\"a\\/b \\\"c\\\".txt\",\"size\":12,\"token\":\"T\"}"
    );
    assert_eq!(
        ClipboardEvent::Text("l1\nl2".into()).to_json(),
        "{\"type\":\"clipboard-text\",\"text\":\"l1\\nl2\"}"
    );
}
