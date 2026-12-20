//! Troubleshooting prompts copied for an AI assistant.

/// Public troubleshooting guide; none is published, so prompts and CLI output omit it.
pub const GUIDE_URL: Option<&str> = None;

/// Replaces the value of every `token=...` parameter (case-insensitive, word start) with
/// `<redacted>`; the value ends at whitespace or one of ``&'"`,;)]``.
pub fn redact(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut copied = 0;
    while i + 6 <= bytes.len() {
        let at_word_start = i == 0 || !is_word_char(text, i);
        if at_word_start && bytes[i..i + 6].eq_ignore_ascii_case(b"token=") {
            let start = i + 6;
            let mut end = start;
            for (off, c) in text[start..].char_indices() {
                if c.is_whitespace() || "&'\"`,;)]".contains(c) {
                    end = start + off;
                    break;
                }
                end = start + off + c.len_utf8();
            }
            if end > start {
                out.push_str(&text[copied..i]);
                out.push_str("token=<redacted>");
                copied = end;
                i = end;
                continue;
            }
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }
    out.push_str(&text[copied..]);
    out
}

/// Whether the character before byte `i` is a regex word character.
fn is_word_char(text: &str, i: usize) -> bool {
    text[..i]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// `macOS <version> (<arch>)`, or on Linux the distribution and architecture.
pub fn os_summary() -> String {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    };
    #[cfg(target_os = "macos")]
    return format!("macOS {} ({arch})", crate::system::os_version_string());
    #[cfg(not(target_os = "macos"))]
    return format!("{} ({arch})", crate::system::os_version_string());
}

/// Version in prompts: the bundle version, else "1.0.0".
pub fn host_version() -> String {
    crate::system::bundle_version().unwrap_or_else(|| "1.0.0".to_string())
}

/// The language tag of the brief for a POSIX locale such as `zh_TW.UTF-8`: `zh-Hant` for
/// Taiwan, Hong Kong, Macau or the Hant script, `zh-Hans` for other Chinese, else `en`.
pub fn language_of_locale(locale: &str) -> &'static str {
    let name = locale
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if !(name == "zh" || name.starts_with("zh_") || name.starts_with("zh-")) {
        return "en";
    }
    if ["_tw", "_hk", "_mo", "-tw", "-hk", "-mo", "hant"]
        .iter()
        .any(|mark| name.contains(mark))
    {
        "zh-Hant"
    } else {
        "zh-Hans"
    }
}

/// The language tag of the brief from the environment's locale (`LC_ALL`, `LC_MESSAGES`,
/// `LANG`, the first that is set).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn locale_language() -> &'static str {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()))
        .unwrap_or_default();
    language_of_locale(&locale)
}

/// The prompt, in Chinese for `zh-Hans` / `zh-Hant`, else English; tokens are redacted.
pub fn compose_brief(
    context: &str,
    error: &str,
    status: &str,
    language_tag: &str,
    platform: &str,
    version: &str,
) -> String {
    let in_chinese = language_tag == "zh-Hans" || language_tag == "zh-Hant";
    let context = redact(context);
    let error = redact(error);
    let status = redact(status);
    if in_chinese {
        let head = match GUIDE_URL {
            Some(url) => format!("参考 {url} 排查以下问题："),
            None => "排查以下问题：".to_string(),
        };
        return format!(
            "{head}\n平台: {platform}\n版本: {version}\n场景: {context}\n错误: {error}\n状态: {status}"
        );
    }
    let head = match GUIDE_URL {
        Some(url) => format!("Troubleshoot this issue using {url}:"),
        None => "Troubleshoot this issue:".to_string(),
    };
    format!(
        "{head}\nPlatform: {platform}\nVersion: {version}\nContext: {context}\nError: {error}\nStatus: {status}"
    )
}

/// True for prerequisite errors with a clear user action (install or log in to Tailscale,
/// enable HTTPS in the admin console).
#[cfg(target_os = "macos")]
pub fn is_tailnet_setup_step(error: &str) -> bool {
    polter_ui::model::is_tailnet_setup_step(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Port of testAITroubleshootPromptFormatAndRedaction (no published guide URL).
    #[test]
    fn prompt_format_and_redaction() {
        let zh = compose_brief(
            "Direct Network",
            "bind failed for http://10.1.4.9:7444/?token=hunter2&lang=de",
            "token=s3cond port=7444",
            "zh-Hans",
            "macOS 14.6.1 (arm64)",
            "2.0.4",
        );
        assert!(zh.starts_with("排查以下问题："));
        assert!(zh.contains("平台: macOS 14.6.1 (arm64)"));
        assert!(zh.contains("版本: 2.0.4"));
        assert!(zh.contains("token=<redacted>&lang=de"));
        assert!(zh.contains("token=<redacted> port=7444"));
        assert!(!zh.contains("hunter2"));
        assert!(!zh.contains("s3cond"));

        let en = compose_brief(
            "Setting up Tailscale on this Mac",
            "exit status 3",
            "offline",
            "en",
            "macOS 14.6.1 (arm64)",
            "2.0.4",
        );
        assert!(en.starts_with("Troubleshoot this issue:"));
        assert!(en.contains("Platform: macOS 14.6.1 (arm64)"));
        assert!(en.contains("Version: 2.0.4"));
        assert!(en.contains("Error: exit status 3"));
    }

    #[test]
    fn locales_pick_the_brief_language() {
        assert_eq!(language_of_locale("zh_CN.UTF-8"), "zh-Hans");
        assert_eq!(language_of_locale("zh_TW.UTF-8"), "zh-Hant");
        assert_eq!(language_of_locale("zh_HK"), "zh-Hant");
        assert_eq!(language_of_locale("zh-Hant"), "zh-Hant");
        assert_eq!(language_of_locale("zh"), "zh-Hans");
        assert_eq!(language_of_locale("de_DE.UTF-8"), "en");
        assert_eq!(language_of_locale("C"), "en");
        assert_eq!(language_of_locale(""), "en");
    }

    #[test]
    fn redaction_matches_word_boundaries_and_case() {
        assert_eq!(redact("TOKEN=abc def"), "token=<redacted> def");
        assert_eq!(redact("mytoken=abc"), "mytoken=abc");
        assert_eq!(redact("a token= b"), "a token= b");
        assert_eq!(redact("(token=x)"), "(token=<redacted>)");
        assert_eq!(redact("x.token=é1,y"), "x.token=<redacted>,y");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn prerequisite_errors() {
        assert!(is_tailnet_setup_step("Set up Tailscale to continue."));
        assert!(is_tailnet_setup_step("Tailscale is not connected."));
        assert!(is_tailnet_setup_step(polter_net::RECONNECTING_MESSAGE));
        assert!(!is_tailnet_setup_step("other"));
    }
}
