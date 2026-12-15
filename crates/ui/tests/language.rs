use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use polter_ui::language::{
    match_supported, relative_time_secs, resolve_system, strings, substitute, table_keys,
    translate, AppLanguage, SUPPORTED_LANGUAGES,
};

static LANG_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn every_key_present_in_every_language() {
    let keys = table_keys();
    assert_eq!(keys.len(), 67);
    let tables = strings();
    assert_eq!(tables.len(), SUPPORTED_LANGUAGES.len());
    for code in SUPPORTED_LANGUAGES {
        let table = tables
            .get(code)
            .unwrap_or_else(|| panic!("missing table {code}"));
        for key in &keys {
            let value = table
                .get(key)
                .unwrap_or_else(|| panic!("{code} missing {key}"));
            assert!(!value.is_empty(), "{code} has empty {key}");
        }
    }
}

#[test]
fn no_duplicate_keys() {
    let keys = table_keys();
    let mut sorted = keys.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), keys.len());
}

#[test]
fn placeholders_match_english() {
    let tables = strings();
    let en = &tables["en"];
    let placeholders = |s: &str| {
        let mut out: Vec<String> = Vec::new();
        let mut rest = s;
        while let Some(i) = rest.find('{') {
            if let Some(j) = rest[i..].find('}') {
                out.push(rest[i..i + j + 1].to_string());
                rest = &rest[i + j + 1..];
            } else {
                break;
            }
        }
        out.sort();
        out
    };
    for key in table_keys() {
        for code in SUPPORTED_LANGUAGES {
            assert_eq!(
                placeholders(&tables[code][key]),
                placeholders(&en[key]),
                "{code} {key}"
            );
        }
    }
}

#[test]
fn app_name_comes_from_brand() {
    let tables = strings();
    assert_eq!(
        tables["en"]["menu.open"],
        format!("Open {}…", polter_brand::APP_NAME)
    );
    assert_eq!(
        tables["en"]["menu.local"],
        format!("{} · Local", polter_brand::APP_NAME)
    );
    assert_eq!(
        tables["ko"]["menu.quit"],
        format!("{} 종료", polter_brand::APP_NAME)
    );
    for code in SUPPORTED_LANGUAGES {
        for (key, value) in &tables[code] {
            assert!(!value.contains("{app}"), "{code} {key}");
            assert!(
                !value.to_lowercase().contains(&["tail", "remote"].concat()),
                "{code} {key}"
            );
        }
    }
}

#[test]
fn english_only_strings_fall_back() {
    assert_eq!(
        translate("en", "direct.noInterface", &[]),
        "No active IPv4 interface"
    );
    assert_eq!(
        translate("ja", "devices.errorTitle", &[]),
        "Could not load devices"
    );
    assert_eq!(
        translate("de", "ai.directFailed", &[]),
        "Direct network couldn’t start on this port."
    );
    assert!(!strings()["ja"].contains_key("direct.noInterface"));
}

#[test]
fn unknown_key_returns_key() {
    assert_eq!(translate("en", "no.such.key", &[]), "no.such.key");
    assert_eq!(translate("xx", "share.copied", &[]), "Copied");
}

#[test]
fn arguments_are_substituted() {
    assert_eq!(
        translate("en", "status.connected", &[("count", "3")]),
        "3 connected"
    );
    assert_eq!(
        translate("en", "alert.openFailed", &[("name", "Studio")]),
        "Could not open Studio"
    );
    assert_eq!(
        translate("ja", "devices.wakeSentVia", &[("host", "mini")]),
        "mini 経由でウェイクパケットを送信しました"
    );
    assert_eq!(substitute("{a}-{a}-{b}", &[("a", "x")]), "x-x-{b}");
    assert_eq!(substitute("{a}", &[]), "{a}");
}

#[test]
fn match_supported_codes() {
    assert_eq!(match_supported("zh-Hant-TW"), Some("zh-Hant"));
    assert_eq!(match_supported("zh_TW"), Some("zh-Hant"));
    assert_eq!(match_supported("zh-HK"), Some("zh-Hant"));
    assert_eq!(match_supported("zh-MO"), Some("zh-Hant"));
    assert_eq!(match_supported("zh-Hans-CN"), Some("zh-Hans"));
    assert_eq!(match_supported("zh"), Some("zh-Hans"));
    assert_eq!(match_supported("pt_BR"), Some("pt"));
    assert_eq!(match_supported("EN-us"), Some("en"));
    assert_eq!(match_supported("  de-AT "), Some("de"));
    assert_eq!(match_supported("it-IT"), None);
    assert_eq!(match_supported(""), None);
    assert_eq!(match_supported("   "), None);
}

#[test]
fn resolve_system_picks_first_supported() {
    assert_eq!(resolve_system(&["it-IT", "fr-CA", "en"]), "fr");
    assert_eq!(resolve_system(&["it", "ru"]), "en");
    let empty: [&str; 0] = [];
    assert_eq!(resolve_system(&empty), "en");
}

#[test]
fn relative_time_formats() {
    assert_eq!(relative_time_secs("en", 30), "just now");
    assert_eq!(relative_time_secs("en", 300), "5m ago");
    assert_eq!(relative_time_secs("en", 7200), "2h ago");
    assert_eq!(relative_time_secs("en", 172_800), "2d ago");
    assert_eq!(relative_time_secs("zh-Hans", 7200), "2 小时前");
    assert_eq!(relative_time_secs("ja", 7200), "2時間前");
    assert_eq!(relative_time_secs("en", -50), "just now");
    assert_eq!(relative_time_secs("en", 59), "just now");
    assert_eq!(relative_time_secs("en", 3599), "59m ago");
    assert_eq!(relative_time_secs("en", 86399), "23h ago");
}

#[test]
fn shared_relative_time_uses_override() {
    let _g = LANG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let lang = AppLanguage::shared();
    let saved = lang.override_code();
    let now = UNIX_EPOCH + Duration::from_secs(1_775_831_025);
    lang.set_override_code(Some("en"));
    assert_eq!(
        lang.relative_time(now - Duration::from_secs(300), now),
        "5m ago"
    );
    lang.set_override_code(Some("ja"));
    assert_eq!(
        lang.relative_time(now - Duration::from_secs(7200), now),
        "2時間前"
    );
    assert_eq!(
        lang.relative_time(now + Duration::from_secs(10), now),
        "たった今"
    );
    lang.set_override_code(saved.as_deref());
    let _ = SystemTime::now();
}

#[test]
fn observers_fire_on_change_only() {
    let _g = LANG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let lang = AppLanguage::shared();
    let saved = lang.override_code();
    lang.set_override_code(Some("en"));
    let hits = std::rc::Rc::new(std::cell::Cell::new(0));
    let h = hits.clone();
    let obs = AppLanguage::observe(move || h.set(h.get() + 1));
    lang.set_override_code(Some("en"));
    assert_eq!(hits.get(), 0);
    lang.set_override_code(Some("de"));
    assert_eq!(hits.get(), 1);
    assert_eq!(lang.t("share.copied"), "Kopiert");
    drop(obs);
    lang.set_override_code(Some("fr"));
    assert_eq!(hits.get(), 1);
    lang.set_override_code(saved.as_deref());
}
