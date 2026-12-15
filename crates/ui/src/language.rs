//! App language: system language resolution, override, lookup with English fallback and
//! relative-time formatting.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use crate::strings::{ENGLISH_ONLY_STRINGS, RAW_KEYS, RAW_TABLES};

/// Language codes the app ships tables for, in table order.
pub const SUPPORTED_LANGUAGES: [&str; 9] = [
    "en", "zh-Hans", "zh-Hant", "ja", "ko", "de", "fr", "es", "pt",
];

type Tables = HashMap<&'static str, HashMap<&'static str, String>>;

/// Built localization tables: language code -> key -> value, with the app name substituted.
pub fn strings() -> &'static HashMap<&'static str, HashMap<&'static str, String>> {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(build_tables)
}

fn brand(value: &str) -> String {
    value.replace("{app}", polter_brand::APP_NAME)
}

fn build_tables() -> Tables {
    let keys: Vec<&'static str> = RAW_KEYS.split('\n').collect();
    let mut result: Tables = HashMap::with_capacity(RAW_TABLES.len());
    for &(code, block) in RAW_TABLES {
        let mut table = HashMap::with_capacity(keys.len() + ENGLISH_ONLY_STRINGS.len());
        for (key, value) in keys.iter().zip(block.split('\n')) {
            table.insert(*key, brand(value));
        }
        if code == "en" {
            for &(key, value) in ENGLISH_ONLY_STRINGS {
                table.insert(key, brand(value));
            }
        }
        result.insert(code, table);
    }
    result
}

/// Every key of the shared key list, in order.
pub fn table_keys() -> Vec<&'static str> {
    RAW_KEYS.split('\n').collect()
}

/// Maps a raw locale identifier ("zh-Hant-TW", "pt_BR", ...) to a supported code.
pub fn match_supported(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if lower.starts_with("zh") {
        if lower.contains("hant")
            || lower.contains("-tw")
            || lower.contains("_tw")
            || lower.contains("-hk")
            || lower.contains("_hk")
            || lower.contains("-mo")
            || lower.contains("_mo")
        {
            return Some("zh-Hant");
        }
        return Some("zh-Hans");
    }
    let replaced = lower.replace('_', "-");
    let base = replaced
        .split('-')
        .find(|s| !s.is_empty())
        .unwrap_or(&lower);
    match base {
        "en" => Some("en"),
        "ja" => Some("ja"),
        "ko" => Some("ko"),
        "de" => Some("de"),
        "fr" => Some("fr"),
        "es" => Some("es"),
        "pt" => Some("pt"),
        _ => None,
    }
}

/// First supported language among `preferred_languages`, or "en".
pub fn resolve_system<S: AsRef<str>>(preferred_languages: &[S]) -> &'static str {
    for raw in preferred_languages {
        if let Some(matched) = match_supported(raw.as_ref()) {
            return matched;
        }
    }
    "en"
}

/// The user's preferred languages as reported by Foundation.
pub fn system_preferred_languages() -> Vec<String> {
    let langs = objc2_foundation::NSLocale::preferredLanguages();
    langs.iter().map(|s| s.to_string()).collect()
}

/// Replaces each `{key}` in `raw` with its value.
pub fn substitute(raw: &str, args: &[(&str, &str)]) -> String {
    if args.is_empty() {
        return raw.to_string();
    }
    let mut out = raw.to_string();
    for (k, v) in args {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}

/// Looks `key` up in `code`, then English, then returns the key itself; then substitutes `args`.
pub fn translate(code: &str, key: &str, args: &[(&str, &str)]) -> String {
    let tables = strings();
    let raw = tables
        .get(code)
        .and_then(|t| t.get(key))
        .or_else(|| tables.get("en").and_then(|t| t.get(key)))
        .map(String::as_str)
        .unwrap_or(key);
    substitute(raw, args)
}

/// Relative time ("just now", "5m ago", ...) for `elapsed_secs` seconds in language `code`.
pub fn relative_time_secs(code: &str, elapsed_secs: i64) -> String {
    let elapsed = elapsed_secs.max(0);
    if elapsed < 60 {
        return translate(code, "time.justNow", &[]);
    }
    if elapsed < 3600 {
        return translate(code, "time.minAgo", &[("n", &(elapsed / 60).to_string())]);
    }
    if elapsed < 86400 {
        return translate(
            code,
            "time.hourAgo",
            &[("n", &(elapsed / 3600).to_string())],
        );
    }
    translate(
        code,
        "time.dayAgo",
        &[("n", &(elapsed / 86400).to_string())],
    )
}

type Listener = (u64, std::rc::Rc<dyn Fn()>);

thread_local! {
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
    static NEXT_LISTENER: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// Handle that unregisters a language-change listener when dropped.
#[derive(Debug)]
pub struct LanguageObserver(u64);

impl Drop for LanguageObserver {
    fn drop(&mut self) {
        let id = self.0;
        let _ = LISTENERS.try_with(|l| {
            if let Ok(mut l) = l.try_borrow_mut() {
                l.retain(|(i, _)| *i != id);
            }
        });
    }
}

/// The app-wide language setting.
#[derive(Debug, Clone, Copy)]
pub struct AppLanguage;

static OVERRIDE_CODE: Mutex<Option<String>> = Mutex::new(None);

impl AppLanguage {
    /// The shared instance.
    pub fn shared() -> AppLanguage {
        AppLanguage
    }

    /// Language picked by the user, if any.
    pub fn override_code(&self) -> Option<String> {
        OVERRIDE_CODE.lock().map(|g| g.clone()).unwrap_or(None)
    }

    /// Sets the override and, when it changed, notifies the listeners on this thread.
    pub fn set_override_code(&self, code: Option<&str>) {
        let changed = match OVERRIDE_CODE.lock() {
            Ok(mut guard) => {
                let new = code.map(str::to_string);
                if *guard == new {
                    false
                } else {
                    *guard = new;
                    true
                }
            }
            Err(_) => false,
        };
        if changed {
            Self::post_did_change();
        }
    }

    fn post_did_change() {
        let listeners: Vec<std::rc::Rc<dyn Fn()>> =
            LISTENERS.with(|l| l.borrow().iter().map(|(_, f)| f.clone()).collect());
        for f in listeners {
            f();
        }
    }

    /// Registers `f` to run after every language change.
    pub fn observe(f: impl Fn() + 'static) -> LanguageObserver {
        let id = NEXT_LISTENER.with(|n| {
            let v = n.get();
            n.set(v + 1);
            v
        });
        LISTENERS.with(|l| l.borrow_mut().push((id, std::rc::Rc::new(f))));
        LanguageObserver(id)
    }

    /// The override, or the first supported system language.
    pub fn resolved_code(&self) -> String {
        match self.override_code() {
            Some(code) => code,
            None => resolve_system(&system_preferred_languages()).to_string(),
        }
    }

    /// Localized string for `key`.
    pub fn t(&self, key: &str) -> String {
        translate(&self.resolved_code(), key, &[])
    }

    /// Localized string for `key` with `{name}` placeholders replaced.
    pub fn t_args(&self, key: &str, args: &[(&str, &str)]) -> String {
        translate(&self.resolved_code(), key, args)
    }

    /// Relative time between `date` and `now`.
    pub fn relative_time(&self, date: SystemTime, now: SystemTime) -> String {
        let elapsed = match now.duration_since(date) {
            Ok(d) => d.as_secs() as i64,
            Err(_) => 0,
        };
        relative_time_secs(&self.resolved_code(), elapsed)
    }
}
