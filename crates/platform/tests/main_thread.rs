//! AppKit checks that must run on the main thread, so this binary has its own `main`.
//! `cargo test --test main_thread -- --ignored` also creates, lists and removes a 1920 x 1080
//! virtual display through `ScreenSet`.

#[cfg(target_os = "macos")]
mod mac {
    use std::process::ExitCode;
    use std::time::{Duration, Instant};

    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::MainThreadMarker;
    use objc2_core_graphics::{CGDisplayCopyDisplayMode, CGMainDisplayID};
    use objc2_foundation::NSString;
    use polter_platform::{
        connected_screens, permissions, screen_display_ids, MemorySettingsStore, ScreenMode,
        ScreenSet, VirtualSize, VIRTUAL_DISPLAY_KEY,
    };

    type Check = fn(MainThreadMarker) -> Result<(), String>;

    fn ensure(cond: bool, what: &str) -> Result<(), String> {
        if cond {
            Ok(())
        } else {
            Err(what.to_string())
        }
    }

    fn list_screens(mtm: MainThreadMarker) -> Result<(), String> {
        let displays = ScreenSet::new(mtm, MemorySettingsStore::default());
        let rows = displays.list();
        ensure(!rows.is_empty(), "no screens listed (headless session?)")?;
        for row in &rows {
            println!(
                "  {} \"{}\" {}x{} px {}x{} @{} primary={} modes={}",
                row.id,
                row.name,
                row.width,
                row.height,
                row.native_width,
                row.native_height,
                row.hz,
                row.primary,
                row.modes.as_ref().map_or(0, Vec::len)
            );
            ensure(row.width > 0 && row.height > 0, "row with zero size")?;
            ensure(!row.synthetic, "unexpected virtual display")?;
            ensure(!row.restorable, "no original mode is saved")?;
            ensure(
                row.modes.as_ref().is_some_and(|m| !m.is_empty()),
                "physical row without modes",
            )?;
            ensure(
                row.id.len() == 36 && row.id == row.id.to_lowercase(),
                "id is not a lower-case UUID",
            )?;
            let resolved = displays
                .resolve(&row.id)
                .ok_or("stable id does not resolve")?;
            ensure(
                displays.row(resolved, None).as_ref() == Some(row),
                "row differs when resolved",
            )?;
        }
        ensure(
            rows.iter().filter(|r| r.primary).count() == 1,
            "not exactly one primary row",
        )?;
        ensure(
            displays.resolve("main") == Some(CGMainDisplayID()),
            "main does not resolve",
        )?;
        ensure(
            displays.resolve(VIRTUAL_DISPLAY_KEY).is_none(),
            "virtual resolves without one",
        )?;
        ensure(
            displays.resolve("not-a-display").is_none(),
            "unknown id resolves",
        )?;
        ensure(
            screen_display_ids(mtm).len() == rows.len(),
            "row count differs from screens",
        )?;
        let status = permissions::status();
        println!(
            "  permissions: screen={} control={}",
            status.screen, status.control
        );
        Ok(())
    }

    fn match_current_mode_is_a_no_op(mtm: MainThreadMarker) -> Result<(), String> {
        let mut displays = ScreenSet::new(mtm, MemorySettingsStore::default());
        let main = CGMainDisplayID();
        let row = displays.row(main, None).ok_or("main display has no row")?;
        let before = CGDisplayCopyDisplayMode(main).ok_or("no current mode")?;
        let retina = row.native_width == row.width * 2;
        if !retina && row.native_width != row.width {
            println!("  skipped: current mode is neither 1x nor 2x");
            return Ok(());
        }
        // Guard: only call match_mode when it is certain to keep the current mode.
        let target = ScreenMode::matching_on_display(main, &before, row.width, row.height, retina)
            .ok_or("current mode does not match itself")?;
        ensure(
            ScreenMode::from_cg(&target).id == ScreenMode::from_cg(&before).id,
            "matching would pick another mode",
        )?;
        displays
            .match_mode(main, row.width, row.height, retina)
            .map_err(|e| e.to_string())?;
        let after = CGDisplayCopyDisplayMode(main).ok_or("no current mode")?;
        ensure(
            ScreenMode::from_cg(&before).id == ScreenMode::from_cg(&after).id,
            "mode changed",
        )?;
        ensure(
            displays.settings().modes_before.is_none(),
            "an original mode was recorded",
        )?;
        let err = displays
            .match_mode(main, 0, row.height, retina)
            .err()
            .ok_or("zero width accepted")?;
        ensure(err.status() == 400, "zero width is not a 400")?;
        let err = displays
            .match_mode(0xFFFF_FFF0, 100, 100, false)
            .err()
            .ok_or("bad id accepted")?;
        ensure(err.status() == 404, "unknown display is not a 404")?;
        Ok(())
    }

    fn virtual_display_round_trip(mtm: MainThreadMarker) -> Result<(), String> {
        let mut displays = ScreenSet::new(mtm, MemorySettingsStore::default());
        let id = create_and_remove(&mut displays)?;
        wait_until_removed(&displays, id)
    }

    fn create_and_remove(displays: &mut ScreenSet<MemorySettingsStore>) -> Result<u32, String> {
        let err = displays
            .ensure_virtual(8193, 1080, false)
            .err()
            .ok_or("8193 accepted")?;
        ensure(
            err.message() == "Display dimensions must be between 1 and 8192 pixels per side.",
            "wrong limit message",
        )?;
        let err = displays
            .ensure_virtual(4097, 1080, true)
            .err()
            .ok_or("4097 at 2x accepted")?;
        ensure(err.message().contains("4096"), "wrong HiDPI limit")?;

        let started = Instant::now();
        displays
            .ensure_virtual(1920, 1080, false)
            .map_err(|e| e.to_string())?;
        println!("  set_virtual took {:?}", started.elapsed());
        let id = displays
            .resolve(VIRTUAL_DISPLAY_KEY)
            .ok_or("virtual does not resolve")?;
        ensure(
            connected_screens().contains(&id),
            "virtual display is not online",
        )?;
        let rows = displays.list();
        let row = rows
            .iter()
            .find(|r| r.synthetic)
            .ok_or("virtual row missing")?;
        println!(
            "  virtual: {} \"{}\" {}x{} px {}x{} modes={:?}",
            row.id, row.name, row.width, row.height, row.native_width, row.native_height, row.modes
        );
        ensure(row.id == VIRTUAL_DISPLAY_KEY, "virtual row id")?;
        ensure((row.width, row.height) == (1920, 1080), "virtual size")?;
        ensure(
            (row.native_width, row.native_height) == (1920, 1080),
            "virtual pixel size",
        )?;
        ensure(row.modes.is_none(), "virtual row lists modes")?;
        ensure(
            displays.settings().virtual_size
                == Some(VirtualSize {
                    width: 1920,
                    height: 1080,
                    retina: false,
                }),
            "virtual display not saved",
        )?;
        displays.drop_virtual().map_err(|e| e.to_string())?;
        ensure(
            displays.settings().virtual_size.is_none(),
            "virtual display still saved",
        )?;
        Ok(id)
    }

    fn wait_until_removed(
        displays: &ScreenSet<MemorySettingsStore>,
        id: u32,
    ) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while connected_screens().contains(&id) && Instant::now() < deadline {
            run_main_loop(Duration::from_millis(50));
        }
        ensure(
            !connected_screens().contains(&id),
            "virtual display still online",
        )?;
        ensure(
            !displays.list().iter().any(|r| r.synthetic),
            "virtual row still listed",
        )?;
        Ok(())
    }

    /// Shared NSApplication, created on first use.
    fn shared_application() -> Option<Retained<AnyObject>> {
        let class = AnyClass::get(c"NSApplication")?;
        // SAFETY: +[NSApplication sharedApplication] on the main thread returns the app object.
        unsafe { msg_send![class, sharedApplication] }
    }

    /// Runs the AppKit event loop for `duration`, as the app's run loop would: WindowServer only
    /// finishes removing a display once the process has handled the reconfiguration events.
    fn run_main_loop(duration: Duration) {
        let deadline = Instant::now() + duration;
        let (Some(app), Some(date_class)) = (shared_application(), AnyClass::get(c"NSDate")) else {
            std::thread::sleep(duration);
            return;
        };
        let mode = NSString::from_str("kCFRunLoopDefaultMode");
        while Instant::now() < deadline {
            let left = deadline
                .saturating_duration_since(Instant::now())
                .as_secs_f64();
            // SAFETY: standard AppKit calls on the main thread with valid arguments; the mask
            // NSUIntegerMax matches any event.
            unsafe {
                let until: Option<Retained<AnyObject>> =
                    msg_send![date_class, dateWithTimeIntervalSinceNow: left];
                let Some(until) = until else { return };
                let event: Option<Retained<AnyObject>> = msg_send![
                    &*app,
                    nextEventMatchingMask: usize::MAX,
                    untilDate: &*until,
                    inMode: &*mode,
                    dequeue: true
                ];
                if let Some(event) = event {
                    let _: () = msg_send![&*app, sendEvent: &*event];
                }
            }
        }
    }

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().collect();
        let ignored = args
            .iter()
            .any(|a| a == "--ignored" || a == "--include-ignored");
        let only_ignored = args.iter().any(|a| a == "--ignored");
        let Some(mtm) = MainThreadMarker::new() else {
            eprintln!("not on the main thread");
            return ExitCode::FAILURE;
        };
        if shared_application().is_none() {
            eprintln!("NSApplication is unavailable");
            return ExitCode::FAILURE;
        }
        let checks: [(&str, Check, bool); 3] = [
            ("list_screens", list_screens, false),
            (
                "match_current_mode_is_a_no_op",
                match_current_mode_is_a_no_op,
                false,
            ),
            (
                "virtual_display_round_trip",
                virtual_display_round_trip,
                true,
            ),
        ];
        let mut failed = 0;
        for (name, check, is_ignored) in checks {
            if (is_ignored && !ignored) || (!is_ignored && only_ignored) {
                println!("test {name} ... ignored");
                continue;
            }
            match check(mtm) {
                Ok(()) => println!("test {name} ... ok"),
                Err(e) => {
                    println!("test {name} ... FAILED: {e}");
                    failed += 1;
                }
            }
        }
        if failed == 0 {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    mac::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {}
