use super::*;
use std::io::Read;

fn temp_root(tag: &str) -> PathBuf {
    let dir = paths::scratch_folder().join(format!(
        "polter-transfer-{tag}-{}",
        paths::new_uuid_string()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read(path: &Path) -> Vec<u8> {
    let mut v = Vec::new();
    File::open(path).unwrap().read_to_end(&mut v).unwrap();
    v
}

fn upload(
    transfer: &PlatformTransfer,
    base: &Path,
    req: UploadRequest<'_>,
    body: &[u8],
) -> Result<(PathBuf, String, i64), TransferError> {
    let req = UploadRequest {
        base_directory_override: Some(base),
        ..req
    };
    let target = transfer.open_leased_upload(&req)?;
    match target.file {
        Some(file) => {
            let mut w = UploadWriter::new(file, target.path.clone());
            w.write_chunk(body)?;
            let size = w.finish()?;
            Ok((target.path, target.relative_path, size))
        }
        None => Ok((target.path, target.relative_path, 0)),
    }
}

// Port of testRelativePathAndTransferIdUploadHeaders (file-system half).
#[test]
fn relative_path_and_transfer_id_upload() {
    let root = temp_root("relpath");
    let _c = Cleanup(root.clone());
    let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
    let body = b"nested folder payload";
    let mut req = UploadRequest::new("file.txt", "clipboard");
    req.relative_path = Some("My%20Folder/sub/file.txt");
    req.transfer_id = Some("job_42-abc");
    let (path, rel, size) = upload(&transfer, &root, req, body).unwrap();
    assert_eq!(path.file_name().unwrap(), "file.txt");
    assert_eq!(rel, "job_42-abc/My Folder/sub/file.txt");
    assert_eq!(size, body.len() as i64);
    assert_eq!(read(&root.join("job_42-abc/My Folder/sub/file.txt")), body);

    let mut bad = UploadRequest::new("evil.txt", "downloads");
    bad.relative_path = Some("../evil.txt");
    let err = upload(&transfer, &root, bad, body).unwrap_err();
    assert_eq!(err.status, 400);
    assert_eq!(err.message, "The relative path is not valid.");
}

// Port of testDirectoryEntryUploadAndFolderCollisionReservation (file-system half).
#[test]
fn directory_entry_upload_and_folder_collision_reservation() {
    let root = temp_root("collide");
    let _c = Cleanup(root.clone());
    let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
    let body1 = b"drop 1 file";
    let body2 = b"drop 2 file";

    let mut r = UploadRequest::new("a.txt", "downloads");
    r.relative_path = Some("Project/a.txt");
    r.transfer_id = Some("drop-1");
    let (_, rel, _) = upload(&transfer, &root, r, body1).unwrap();
    assert_eq!(rel, "Project/a.txt");

    let mut r = UploadRequest::new("empty", "downloads");
    r.is_directory = true;
    r.relative_path = Some("Project/empty");
    r.transfer_id = Some("drop-1");
    let (path, rel, size) = upload(&transfer, &root, r, b"").unwrap();
    assert_eq!(path.file_name().unwrap(), "empty");
    assert_eq!(rel, "Project/empty");
    assert_eq!(size, 0);
    assert!(root.join("Project/empty").is_dir());

    let mut r = UploadRequest::new("a.txt", "downloads");
    r.relative_path = Some("Project/a.txt");
    r.transfer_id = Some("drop-2");
    let (_, rel, _) = upload(&transfer, &root, r, body2).unwrap();
    assert_eq!(rel, "Project (1)/a.txt");

    let mut r = UploadRequest::new("empty", "downloads");
    r.is_directory = true;
    r.relative_path = Some("Project/empty");
    r.transfer_id = Some("drop-2");
    let (_, rel, _) = upload(&transfer, &root, r, b"").unwrap();
    assert_eq!(rel, "Project (1)/empty");
    assert!(root.join("Project (1)/empty").is_dir());
    assert_eq!(read(&root.join("Project/a.txt")), body1);
    assert_eq!(read(&root.join("Project (1)/a.txt")), body2);
}

#[test]
fn file_name_collisions_number_before_extension() {
    let root = temp_root("names");
    let _c = Cleanup(root.clone());
    let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
    let names: Vec<String> = (0..3)
        .map(|_| {
            let (p, rel, _) = upload(
                &transfer,
                &root,
                UploadRequest::new("report.pdf", "downloads"),
                b"x",
            )
            .unwrap();
            assert_eq!(p.file_name().unwrap().to_string_lossy(), rel);
            rel
        })
        .collect();
    assert_eq!(names, ["report.pdf", "report (1).pdf", "report (2).pdf"]);

    let names: Vec<String> = (0..2)
        .map(|_| {
            upload(
                &transfer,
                &root,
                UploadRequest::new("README", "downloads"),
                b"x",
            )
            .unwrap()
            .1
        })
        .collect();
    assert_eq!(names, ["README", "README (1)"]);

    let names: Vec<String> = (0..2)
        .map(|_| {
            upload(
                &transfer,
                &root,
                UploadRequest::new(".bashrc", "downloads"),
                b"x",
            )
            .unwrap()
            .1
        })
        .collect();
    assert_eq!(names, [".bashrc", ".bashrc (1)"]);

    let names: Vec<String> = (0..2)
        .map(|_| {
            upload(
                &transfer,
                &root,
                UploadRequest::new("a.tar.gz", "downloads"),
                b"x",
            )
            .unwrap()
            .1
        })
        .collect();
    assert_eq!(names, ["a.tar.gz", "a.tar (1).gz"]);

    let (_, rel, _) = upload(
        &transfer,
        &root,
        UploadRequest::new("sub%2Fevil%3A.txt", "downloads"),
        b"x",
    )
    .unwrap();
    assert_eq!(rel, "evil_.txt");
}

#[test]
fn exhausted_collisions_fall_back_to_uuid_prefix() {
    let root = temp_root("uuid");
    let _c = Cleanup(root.clone());
    File::create(root.join("n.txt")).unwrap();
    for i in 1..=999 {
        File::create(root.join(format!("n ({i}).txt"))).unwrap();
    }
    let (path, _) = create_fresh_file(&root, "n.txt").unwrap();
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(name.len(), 36 + 1 + "n.txt".len());
    assert!(name.ends_with("-n.txt"));
}

#[test]
fn directory_upload_without_relative_path_uses_sanitized_name() {
    let root = temp_root("dirname");
    let _c = Cleanup(root.clone());
    let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
    let mut r = UploadRequest::new("Photos", "downloads");
    r.is_directory = true;
    let (path, rel, _) = upload(&transfer, &root, r, b"").unwrap();
    assert_eq!(rel, "Photos");
    assert!(path.is_dir());
}

#[test]
fn invalid_transfer_id_is_rejected() {
    let root = temp_root("tid");
    let _c = Cleanup(root.clone());
    let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
    let mut r = UploadRequest::new("a.txt", "downloads");
    r.transfer_id = Some("a.b");
    let err = upload(&transfer, &root, r, b"x").unwrap_err();
    assert_eq!(
        err,
        TransferError::new("The transfer ID is not valid.", 400)
    );
    let mut r = UploadRequest::new("a.txt", "downloads");
    r.transfer_id = Some("");
    assert!(upload(&transfer, &root, r, b"x").is_ok());
}

#[test]
fn same_transfer_id_reuses_reserved_top_directory() {
    let root = temp_root("reuse");
    let _c = Cleanup(root.clone());
    std::fs::create_dir(root.join("Album")).unwrap();
    let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
    for leaf in ["Album/1.jpg", "Album/2.jpg"] {
        let mut r = UploadRequest::new("x", "desktop");
        r.relative_path = Some(leaf);
        r.transfer_id = Some("t1");
        let (_, rel, _) = upload(&transfer, &root, r, b"x").unwrap();
        assert!(rel.starts_with("Album (1)/"), "{rel}");
    }
    // Reservations are keyed by destination too.
    let mut r = UploadRequest::new("x", "downloads");
    r.relative_path = Some("Album/3.jpg");
    r.transfer_id = Some("t1");
    let (_, rel, _) = upload(&transfer, &root, r, b"x").unwrap();
    assert_eq!(rel, "Album (2)/3.jpg");
}

// Symlinks need privileges on Windows.
#[cfg(unix)]
#[test]
fn subdirectory_through_a_file_or_symlink_is_rejected() {
    let root = temp_root("subdir");
    let _c = Cleanup(root.clone());
    File::create(root.join("plain")).unwrap();
    std::os::unix::fs::symlink(&root, root.join("link")).unwrap();
    let transfer = PlatformTransfer::with_clipboard_dir(root.join("clip"));
    for rel in ["plain/a.txt", "link/a.txt"] {
        let mut r = UploadRequest::new("a.txt", "downloads");
        r.relative_path = Some(rel);
        let err = upload(&transfer, &root, r, b"x").unwrap_err();
        assert_eq!(
            err,
            TransferError::new("The destination path is not valid.", 400)
        );
    }
}

#[test]
fn writer_batches_and_finishes() {
    let root = temp_root("writer");
    let _c = Cleanup(root.clone());
    let path = root.join("w.bin");
    let file = File::create(&path).unwrap();
    let mut w = UploadWriter::new(file, path.clone());
    w.write_chunk(&[1u8; 1000]).unwrap();
    assert_eq!(w.written_len(), 0);
    w.write_chunk(&[2u8; 70000]).unwrap();
    assert_eq!(w.written_len(), 71000);
    w.write_chunk(&[3u8; 70000]).unwrap();
    assert_eq!(w.written_len(), 141000);
    w.write_chunk(&[4u8; 10]).unwrap();
    assert_eq!(w.finish().unwrap(), 141010);
    let data = read(&path);
    assert_eq!(data.len(), 141010);
    assert_eq!(data[0], 1);
    assert_eq!(data[141009], 4);
}

#[test]
fn dropped_writer_removes_partial_file() {
    let root = temp_root("abort");
    let _c = Cleanup(root.clone());
    let path = root.join("partial.bin");
    let mut w = UploadWriter::new(File::create(&path).unwrap(), path.clone());
    w.write_chunk(&[0u8; 100_000]).unwrap();
    drop(w);
    assert!(!path.exists());
    let w = UploadWriter::new(File::create(&path).unwrap(), path.clone());
    w.abort();
    assert!(!path.exists());
}

// Port of testValidateFolderDestinationRequiresLiveProbeAndRejectsUnprobedHomeTraversalAndSymlinks.
// Symlinks need privileges on Windows.
#[cfg(unix)]
#[test]
fn validate_folder_destination_requires_live_probe() {
    let root = temp_root("drop-test");
    let _c = Cleanup(root.clone());
    let projects = root.join("Projects");
    let unprobed = root.join("Unprobed");
    let symlink = root.join("link-to-projects");
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::create_dir_all(&unprobed).unwrap();
    std::os::unix::fs::symlink(&projects, &symlink).unwrap();
    let s = |p: &Path| p.to_string_lossy().into_owned();

    let transfer = PlatformTransfer::new();
    #[cfg(target_os = "macos")]
    let home = objc2_foundation::NSHomeDirectory().to_string();
    #[cfg(not(target_os = "macos"))]
    let home = std::env::var("HOME").unwrap();
    assert_eq!(
        transfer.check_folder_dest(&home, false).unwrap_err().status,
        403
    );
    assert_eq!(
        transfer
            .check_folder_dest(&s(&projects), false)
            .unwrap_err()
            .status,
        403
    );
    assert!(transfer.check_folder_dest(&s(&unprobed), false).is_err());

    assert!(transfer.note_probe_folder(&s(&projects)).is_some());
    let resolved = transfer.check_folder_dest(&s(&projects), false).unwrap();
    assert_eq!(
        resolved,
        PathBuf::from(resolve_canonical_path(&s(&projects)))
    );
    assert!(transfer.check_folder_dest(&s(&unprobed), false).is_err());

    assert!(transfer
        .check_folder_dest(&format!("{}/Projects/../Projects", s(&root)), false)
        .is_err());
    assert!(transfer.check_folder_dest("relative/path", false).is_err());
    assert!(transfer.check_folder_dest(&s(&symlink), false).is_err());
    assert!(transfer
        .check_folder_dest(&format!("{}/does-not-exist", s(&root)), false)
        .is_err());
}

#[test]
fn validate_folder_destination_statuses_and_trailing_slash() {
    let root = temp_root("dest-status");
    let _c = Cleanup(root.clone());
    let transfer = PlatformTransfer::new();
    let p = root.to_string_lossy().into_owned();
    assert!(transfer.note_probe_folder(&p).is_some());
    assert!(transfer.check_folder_dest(&format!("{p}/"), false).is_ok());
    assert_eq!(
        transfer.check_folder_dest("%zz", true).unwrap_err(),
        TransferError::new("The destination folder is not valid.", 400)
    );
    assert_eq!(
        transfer
            .check_folder_dest(&format!("{p}\\x"), false)
            .unwrap_err()
            .status,
        400
    );
    assert_eq!(
        transfer
            .check_folder_dest(&format!("{p}\u{1}"), false)
            .unwrap_err()
            .status,
        400
    );
    let long = format!("/{}", "a".repeat(2048));
    assert_eq!(
        transfer.check_folder_dest(&long, false).unwrap_err().status,
        400
    );
    assert!(transfer.note_probe_folder("relative").is_none());
    assert!(transfer.note_probe_folder(&format!("{p}/../x")).is_none());
    assert!(transfer.note_probe_folder("").is_none());
}

// Port of testCreateUploadFileToProbedFolderWritesIntoExactDirectory.
#[test]
fn create_upload_file_to_probed_folder_writes_into_exact_directory() {
    let target = temp_root("folder-upload");
    let _c = Cleanup(target.clone());
    let transfer = PlatformTransfer::new();
    let encoded = target
        .to_string_lossy()
        .replace('%', "%25")
        .replace(' ', "%20");

    let req = UploadRequest::new("note.txt", "folder");
    assert!(transfer.open_upload_file(&req).is_err());

    assert!(transfer
        .note_probe_folder(&target.to_string_lossy())
        .is_some());
    let mut req = UploadRequest::new("report.pdf", "folder");
    req.destination_path = Some(&encoded);
    let (path, file, rel) = transfer.open_upload_file(&req).unwrap();
    let mut file = file.unwrap();
    file.write_all(b"hello").unwrap();
    drop(file);
    assert_eq!(
        resolve_canonical_path(&path.parent().unwrap().to_string_lossy()),
        resolve_canonical_path(&target.to_string_lossy())
    );
    assert_eq!(rel, "report.pdf");
    assert_eq!(read(&path), b"hello");
}

#[test]
fn missing_destination_folder_is_400() {
    let transfer = PlatformTransfer::new();
    let mut req = UploadRequest::new("note.txt", "folder");
    assert_eq!(
        transfer.open_upload_file(&req).unwrap_err(),
        TransferError::new("No destination folder was given.", 400)
    );
    req.destination_path = Some("");
    assert_eq!(transfer.open_upload_file(&req).unwrap_err().status, 400);
}

static FAKE_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
fn fake_clock() -> f64 {
    FAKE_NOW.load(Ordering::SeqCst) as f64
}

#[test]
fn probed_folder_expires_unless_leased() {
    let root = temp_root("lease");
    let _c = Cleanup(root.clone());
    let mut transfer = PlatformTransfer::new();
    transfer.set_clock(fake_clock);
    let p = root.to_string_lossy().into_owned();
    FAKE_NOW.store(1000, Ordering::SeqCst);
    transfer.note_probe_folder(&p).unwrap();

    let mut req = UploadRequest::new("a.txt", "folder");
    req.destination_path = Some(&p);
    let target = transfer.open_leased_upload(&req).unwrap();
    assert!(target.lease.is_some());

    // Past the TTL, an active lease keeps the folder allowed.
    FAKE_NOW.store(1000 + 16 * 60, Ordering::SeqCst);
    assert!(transfer.check_folder_dest(&p, false).is_ok());
    drop(target);

    // Released at t=1960: allowed until 1960 + 900.
    FAKE_NOW.store(1960 + 899, Ordering::SeqCst);
    assert!(transfer.check_folder_dest(&p, false).is_ok());
    FAKE_NOW.store(1960 + 899 + 901, Ordering::SeqCst);
    assert_eq!(
        transfer.check_folder_dest(&p, false).unwrap_err(),
        TransferError::new("Files cannot be saved to that folder.", 403)
    );

    // Directory entries never take a lease.
    transfer.note_probe_folder(&p).unwrap();
    let mut req = UploadRequest::new("sub", "folder");
    req.destination_path = Some(&p);
    req.is_directory = true;
    let target = transfer.open_leased_upload(&req).unwrap();
    assert!(target.lease.is_none());
    assert!(target.file.is_none());
}

#[test]
fn lease_release_is_idempotent() {
    let root = temp_root("lease2");
    let _c = Cleanup(root.clone());
    let transfer = PlatformTransfer::new();
    let p = root.to_string_lossy().into_owned();
    transfer.note_probe_folder(&p).unwrap();
    let mut req = UploadRequest::new("a.txt", "folder");
    req.destination_path = Some(&p);
    let t1 = transfer.open_leased_upload(&req).unwrap();
    let t2 = transfer.open_leased_upload(&req).unwrap();
    let canonical = resolve_canonical_path(&p);
    let count = || lock(&transfer.cache).seen_folders[&canonical].lease_count;
    assert_eq!(count(), 2);
    let l1 = t1.lease.unwrap();
    l1.release();
    l1.release();
    drop(l1);
    assert_eq!(count(), 1);
    drop(t2);
    assert_eq!(count(), 0);
}

// Symlinks need privileges on Windows.
#[cfg(unix)]
#[test]
fn resolve_clipboard_files_skips_unsafe_and_symlinks() {
    let root = temp_root("clipres");
    let _c = Cleanup(root.clone());
    let clip = root.join("clip");
    let transfer = PlatformTransfer::with_clipboard_dir(clip.clone());
    assert_eq!(
        transfer.pasted_files(&["a.txt".into()]).unwrap_err(),
        TransferError::new("None of the clipboard files are usable.", 400)
    );
    std::fs::create_dir_all(clip.join("t1/dir")).unwrap();
    std::fs::write(clip.join("t1/a.png"), b"x").unwrap();
    std::fs::write(clip.join("t1/dir/b.txt"), b"x").unwrap();
    std::os::unix::fs::symlink(clip.join("t1/a.png"), clip.join("t1/link.png")).unwrap();
    let names: Vec<String> = [
        "t1/a.png",
        "t1/dir",
        "t1/dir/b.txt",
        "t1/link.png",
        "t1/missing",
        "../etc",
        "t1/a.png/x",
        "t1%2Fa.png",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let items = transfer.pasted_files(&names).unwrap();
    assert_eq!(
        items,
        vec![
            PastedFile {
                path: clip.join("t1/a.png"),
                is_plain_file: true
            },
            PastedFile {
                path: clip.join("t1/dir"),
                is_plain_file: false
            },
            PastedFile {
                path: clip.join("t1/dir/b.txt"),
                is_plain_file: true
            },
        ]
    );
}

#[test]
fn clipboard_destination_creates_staging_and_prunes_old_entries() {
    let root = temp_root("clipdest");
    let _c = Cleanup(root.clone());
    let clip = root.join("clip");
    std::fs::create_dir_all(clip.join("old")).unwrap();
    std::fs::write(clip.join(".hidden"), b"x").unwrap();
    let old = SystemTime::now() - std::time::Duration::from_secs(25 * 3600);
    File::options()
        .write(true)
        .open(clip.join(".hidden"))
        .unwrap()
        .set_modified(old)
        .unwrap();
    let dir_handle = File::open(clip.join("old")).unwrap();
    dir_handle.set_modified(old).unwrap();
    let transfer = PlatformTransfer::with_clipboard_dir(clip.clone());
    let mut req = UploadRequest::new("shot.png", "clipboard");
    req.transfer_id = Some("tx");
    let (path, file, rel) = transfer.open_upload_file(&req).unwrap();
    assert!(file.is_some());
    assert_eq!(rel, "tx/shot.png");
    assert_eq!(path, clip.join("tx/shot.png"));
    assert!(!clip.join("old").exists());
    assert!(clip.join(".hidden").exists());
}
