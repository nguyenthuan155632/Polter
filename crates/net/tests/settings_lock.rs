//! The settings file lock holds across open files, as it does across processes.

use std::fs::OpenOptions;
use std::time::Duration;

use polter_net::settings;

#[test]
fn an_update_waits_for_another_holder_of_the_lock_file() {
    let dir = std::env::temp_dir().join(format!("net-settings-lock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");
    settings::update(&path, |root| {
        root.insert("first", 1);
    })
    .unwrap();

    // Another process's lock: a separate open of the lock file, locked exclusively.
    let other = OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join("settings.json.lock"))
        .unwrap();
    other.lock().unwrap();

    let writer_path = path.clone();
    let writer = std::thread::spawn(move || {
        settings::update(&writer_path, |root| {
            root.insert("second", 2);
        })
    });
    std::thread::sleep(Duration::from_millis(300));
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(
        !before.contains("second"),
        "the update ran while the lock was held"
    );
    other.unlock().unwrap();
    writer.join().unwrap().unwrap();
    let after = settings::read_object(&path);
    assert_eq!(after.int("first"), Some(1));
    assert_eq!(after.int("second"), Some(2));
    let _ = std::fs::remove_dir_all(&dir);
}
