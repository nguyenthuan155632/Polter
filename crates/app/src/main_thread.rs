//! Services that live on the main thread (pasteboard sync, displays) and the hop that runs
//! work there from the HTTP threads. On Linux, which has no main-thread rule, a
//! [`ThreadMain`] thread plays that part.

#[cfg(target_os = "macos")]
use std::cell::OnceCell;
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;

#[cfg(target_os = "macos")]
use objc2::MainThreadMarker;
use polter_json::{Object, Value};
use polter_platform::{
    DisplayRow, DisplaySettings, DisplaySettingsStore, ScreenMode, ScreenSet, SystemError,
    VirtualSize,
};
use polter_transfer::ClipboardSync;

/// Display operations of the host (the platform service, or a test double).
pub trait Displays {
    /// Rows of every display.
    fn list(&self) -> Vec<DisplayRow>;
    /// Display id for an API id (`main`, `virtual`, a stable id).
    fn resolve(&self, id: &str) -> Option<u32>;
    /// Row of one display.
    fn row(&self, id: u32) -> Option<DisplayRow>;
    /// Creates or resizes the virtual display.
    fn ensure_virtual(&mut self, width: i64, height: i64, retina: bool) -> Result<(), SystemError>;
    /// Matches a display to the viewer's size.
    fn match_mode(
        &mut self,
        id: u32,
        width: i64,
        height: i64,
        retina: bool,
    ) -> Result<(), SystemError>;
    /// Restores a display's original mode.
    fn revert_mode(&mut self, id: u32) -> Result<(), SystemError>;
    /// Removes the virtual display.
    fn drop_virtual(&mut self) -> Result<(), SystemError>;
    /// Recreates the saved virtual display.
    fn revive_virtual(&mut self) -> Result<(), SystemError>;
    /// Restores physical displays after the last session.
    fn revert_physical(&mut self);
    /// Display id of the virtual display the user made, if any.
    fn virtual_id(&self) -> Option<u32> {
        None
    }
    /// Display id of the room display made for a shared window, if any.
    fn room_id(&self) -> Option<u32> {
        None
    }
    /// Makes the room display, or grows it, to at least `side` x `side` points; its id.
    fn ensure_room(&mut self, _side: i64, _retina: bool) -> Result<u32, SystemError> {
        Err(SystemError::new(
            "This computer cannot make a virtual display.",
            404,
        ))
    }
    /// Removes the room display.
    fn drop_room(&mut self) {}
}

impl<S: DisplaySettingsStore> Displays for ScreenSet<S> {
    fn list(&self) -> Vec<DisplayRow> {
        ScreenSet::list(self)
    }
    fn resolve(&self, id: &str) -> Option<u32> {
        ScreenSet::resolve(self, id)
    }
    fn row(&self, id: u32) -> Option<DisplayRow> {
        ScreenSet::row(self, id, None)
    }
    fn ensure_virtual(&mut self, width: i64, height: i64, retina: bool) -> Result<(), SystemError> {
        ScreenSet::ensure_virtual(self, width, height, retina)
    }
    fn match_mode(
        &mut self,
        id: u32,
        width: i64,
        height: i64,
        retina: bool,
    ) -> Result<(), SystemError> {
        ScreenSet::match_mode(self, id, width, height, retina)
    }
    fn revert_mode(&mut self, id: u32) -> Result<(), SystemError> {
        ScreenSet::undo_mode(self, id, false)
    }
    fn drop_virtual(&mut self) -> Result<(), SystemError> {
        ScreenSet::drop_virtual(self)
    }
    fn revive_virtual(&mut self) -> Result<(), SystemError> {
        ScreenSet::revive_virtual(self)
    }
    fn revert_physical(&mut self) {
        ScreenSet::revert_physical(self)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn virtual_id(&self) -> Option<u32> {
        ScreenSet::virtual_screen_id(self)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn room_id(&self) -> Option<u32> {
        ScreenSet::room_screen_id(self)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn ensure_room(&mut self, side: i64, retina: bool) -> Result<u32, SystemError> {
        ScreenSet::ensure_room(self, side, retina)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn drop_room(&mut self) {
        ScreenSet::drop_room(self)
    }
}

/// JSON form of a display row; `modes` comes last and only when present.
pub fn display_row_json(row: &DisplayRow) -> Object {
    let mut o = polter_json::object! {
        "id" => row.id.as_str(),
        "name" => row.name.as_str(),
        "width" => row.width,
        "height" => row.height,
        "pixelWidth" => row.native_width,
        "pixelHeight" => row.native_height,
        "refreshRate" => row.hz,
        "primary" => row.primary,
        "isVirtual" => row.synthetic,
        "canRestore" => row.restorable,
    };
    if let Some(modes) = &row.modes {
        let list: Vec<Value> = modes
            .iter()
            .map(|m| Value::Array(m.iter().map(|v| Value::from(*v)).collect()))
            .collect();
        o.insert("modes", Value::Array(list));
    }
    o
}

/// Display settings kept in the shared settings file (`virtualDisplay`, `originalModes`,
/// `appliedModes`); other keys in the file are left as they are.
#[derive(Debug, Clone)]
pub struct FileDisplayStore {
    path: Option<PathBuf>,
}

impl FileDisplayStore {
    /// Store on the settings file (the override variable is read at each access).
    pub fn new() -> Self {
        Self { path: None }
    }

    /// Store on an explicit file.
    pub fn at(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> PathBuf {
        self.path
            .clone()
            .unwrap_or_else(polter_net::settings::default_path)
    }
}

impl Default for FileDisplayStore {
    fn default() -> Self {
        Self::new()
    }
}

fn mode_from(dict: &Object) -> Option<ScreenMode> {
    ScreenMode::from_dictionary(
        dict.int("id")?,
        dict.int("width")?,
        dict.int("height")?,
        dict.int("pixelWidth")?,
        dict.int("pixelHeight")?,
        dict.double("refreshRate")?,
    )
}

fn mode_json(m: &ScreenMode) -> Object {
    polter_json::object! {
        "id" => i64::from(m.id),
        "width" => m.width,
        "height" => m.height,
        "pixelWidth" => m.native_width,
        "pixelHeight" => m.native_height,
        "refreshRate" => m.hz,
    }
}

fn modes_from(dict: &Object, key: &str) -> Option<std::collections::BTreeMap<String, ScreenMode>> {
    let raw = dict.object(key)?;
    Some(
        raw.iter()
            .filter_map(|(k, v)| Some((k.clone(), mode_from(v.as_object()?)?)))
            .collect(),
    )
}

/// Decodes the display part of a settings object.
pub fn display_settings_from(dict: &Object) -> DisplaySettings {
    DisplaySettings {
        virtual_size: dict.object("virtualDisplay").and_then(|v| {
            Some(VirtualSize {
                width: v.int("width")?,
                height: v.int("height")?,
                retina: v.bool("hiDPI")?,
            })
        }),
        modes_before: modes_from(dict, "originalModes"),
        modes_set: modes_from(dict, "appliedModes"),
    }
}

/// Writes the display part into a settings object; `None` fields remove their keys.
pub fn apply_display_settings(root: &mut Object, s: &DisplaySettings) {
    match &s.virtual_size {
        Some(v) => {
            root.insert(
                "virtualDisplay",
                polter_json::object! { "width" => v.width, "height" => v.height, "hiDPI" => v.retina },
            );
        }
        None => {
            root.remove("virtualDisplay");
        }
    }
    for (key, modes) in [
        ("originalModes", &s.modes_before),
        ("appliedModes", &s.modes_set),
    ] {
        match modes {
            Some(m) => {
                let o: Object = m.iter().map(|(k, v)| (k.clone(), mode_json(v))).collect();
                root.insert(key, o);
            }
            None => {
                root.remove(key);
            }
        }
    }
}

impl DisplaySettingsStore for FileDisplayStore {
    fn load(&mut self) -> Result<Option<DisplaySettings>, SystemError> {
        let path = self.path();
        if !path.exists() {
            return Ok(None);
        }
        let data = std::fs::read(&path).map_err(|e| SystemError::internal(io_text(&e)))?;
        let dict =
            polter_net::decode_object(&data).map_err(|e| SystemError::new(e.message, e.status))?;
        Ok(Some(display_settings_from(&dict)))
    }

    fn save(&mut self, settings: &DisplaySettings) -> Result<(), SystemError> {
        polter_net::settings::update(&self.path(), |root| apply_display_settings(root, settings))
            .map_err(|e| SystemError::internal(io_text(&e)))
    }
}

/// Description of an OS error without the " (os error N)" suffix.
pub fn io_text(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(p) => text[..p].to_string(),
        None => text,
    }
}

/// What runs on the main thread.
pub struct MainServices {
    /// Pasteboard sync with viewers.
    pub clipboard: ClipboardSync,
    /// Displays.
    pub displays: RefCell<Box<dyn Displays>>,
}

/// A main-thread job.
pub type MainJob = Box<dyn FnOnce(&MainServices) + Send>;

/// Runs jobs on the thread that owns the [`MainServices`] and waits for them.
pub trait MainExecutor: Send + Sync {
    /// Runs `job` there and returns once it finished.
    fn exec(&self, job: MainJob);
    /// Queues `job` there without waiting.
    fn post(&self, job: MainJob);
}

/// Runs `f` on the main services and returns its result.
pub fn on_main<R: Send + 'static>(
    executor: &dyn MainExecutor,
    f: impl FnOnce(&MainServices) -> R + Send + 'static,
) -> Option<R> {
    let (tx, rx) = mpsc::channel();
    executor.exec(Box::new(move |services| {
        let _ = tx.send(f(services));
    }));
    rx.recv().ok()
}

#[cfg(target_os = "macos")]
thread_local! {
    static SERVICES: OnceCell<MainServices> = const { OnceCell::new() };
}

/// The app's executor: the main dispatch queue and the services installed with
/// [`DispatchMain::install`].
#[cfg(target_os = "macos")]
pub struct DispatchMain;

#[cfg(target_os = "macos")]
impl DispatchMain {
    /// Installs the services on the main thread; later calls are ignored.
    pub fn install(_mtm: MainThreadMarker, services: MainServices) {
        SERVICES.with(|cell| {
            let _ = cell.set(services);
        });
    }

    /// Runs `f` with the services when called on the main thread after installation.
    pub fn with<R>(_mtm: MainThreadMarker, f: impl FnOnce(&MainServices) -> R) -> Option<R> {
        SERVICES.with(|cell| cell.get().map(f))
    }
}

#[cfg(target_os = "macos")]
impl MainExecutor for DispatchMain {
    fn exec(&self, job: MainJob) {
        dispatch2::run_on_main(move |mtm| {
            let _ = DispatchMain::with(mtm, job);
        });
    }

    fn post(&self, job: MainJob) {
        dispatch2::DispatchQueue::main().exec_async(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                let _ = DispatchMain::with(mtm, job);
            }
        });
    }
}

/// An executor on a dedicated thread that plays the main thread (tests, tools).
pub struct ThreadMain {
    tx: std::sync::Mutex<mpsc::Sender<MainJob>>,
}

impl ThreadMain {
    /// Starts the thread; `make` builds the services on it.
    pub fn start(make: impl FnOnce() -> MainServices + Send + 'static) -> Arc<ThreadMain> {
        let (tx, rx) = mpsc::channel::<MainJob>();
        std::thread::spawn(move || {
            let services = make();
            for job in rx {
                job(&services);
            }
        });
        Arc::new(ThreadMain {
            tx: std::sync::Mutex::new(tx),
        })
    }
}

impl MainExecutor for ThreadMain {
    fn exec(&self, job: MainJob) {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let job: MainJob = Box::new(move |s| {
            job(s);
            let _ = done_tx.send(());
        });
        let sent = self
            .tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(job)
            .is_ok();
        if sent {
            let _ = done_rx.recv();
        }
    }

    fn post(&self, job: MainJob) {
        let _ = self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_settings_round_trip_keeps_other_keys() {
        let mut root = polter_json::object! { "directNetwork" => "x" };
        let mut originals = std::collections::BTreeMap::new();
        originals.insert(
            "abc".to_string(),
            ScreenMode::from_dictionary(5, 1440, 900, 2880, 1800, 60.0).unwrap(),
        );
        let s = DisplaySettings {
            virtual_size: Some(VirtualSize {
                width: 1920,
                height: 1080,
                retina: true,
            }),
            modes_before: Some(originals),
            modes_set: None,
        };
        apply_display_settings(&mut root, &s);
        assert_eq!(root.str("directNetwork"), Some("x"));
        assert_eq!(display_settings_from(&root), s);
        let text = polter_json::to_string(&Value::Object(
            root.object("virtualDisplay").unwrap().clone(),
        ))
        .unwrap();
        assert_eq!(text, "{\"width\":1920,\"height\":1080,\"hiDPI\":true}");
        apply_display_settings(&mut root, &DisplaySettings::default());
        assert!(!root.contains_key("virtualDisplay"));
        assert!(!root.contains_key("originalModes"));
    }

    #[test]
    fn file_store_missing_file_and_invalid_json() {
        let dir = std::env::temp_dir().join(format!("polter-app-store-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("settings.json");
        let _ = std::fs::remove_file(&path);
        let mut store = FileDisplayStore::at(path.clone());
        assert_eq!(store.load(), Ok(None));
        std::fs::write(&path, b"[1]").unwrap();
        let err = store.load().unwrap_err();
        assert_eq!(
            (err.message(), err.status()),
            ("Expected a JSON object.", 400)
        );
        std::fs::write(&path, b"{\"keep\":1}").unwrap();
        store.save(&DisplaySettings::default()).unwrap();
        let back = polter_net::settings::read_object(&path);
        assert_eq!(back.int("keep"), Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
