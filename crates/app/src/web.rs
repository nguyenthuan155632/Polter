//! The web viewer's files and the static route's path rules.

use std::borrow::Cow;
use std::collections::HashMap;

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));
}

/// Content type of `index.html`.
pub const HTML_TYPE: &str = "text/html; charset=utf-8";
/// Fixed path that answers with the page's apple-touch-icon, whatever file the page names.
pub const TOUCH_ICON_ALIAS_PATH: &str = "/icon-180.png";

/// One served file.
#[derive(Clone, Debug)]
pub struct WebFile {
    /// Content type.
    pub mime: &'static str,
    /// File bytes.
    pub bytes: Cow<'static, [u8]>,
}

/// The files the static route serves: the page plus every other file by its path.
#[derive(Clone, Debug, Default)]
pub struct WebAssets {
    /// Page served at `/` and `/display/*`.
    pub index: Option<Cow<'static, [u8]>>,
    /// Other files by served path (`/src/main.js`).
    pub files: HashMap<String, WebFile>,
    /// Path of the apple-touch-icon file, also served at [`TOUCH_ICON_ALIAS_PATH`].
    pub apple_touch_icon: Option<String>,
}

/// Which file a request path names, before looking it up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaticResource {
    /// The page.
    Index,
    /// A file with a served extension.
    File(String, &'static str),
}

/// Content type of a served extension.
pub fn content_type(ext: &str) -> Option<&'static str> {
    match ext {
        "js" => Some("text/javascript"),
        "css" => Some("text/css"),
        "svg" => Some("image/svg+xml"),
        "webmanifest" => Some("application/manifest+json"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Resource for a decoded request path: `/` and `/display/...` name the page; other paths
/// name a file when their extension is served. `None` answers 404 "Not found.".
pub fn static_resource(path: &str) -> Option<StaticResource> {
    if path == "/" || path.starts_with("/display/") {
        return Some(StaticResource::Index);
    }
    let name = path.rsplit('/').next().unwrap_or("");
    let ext = match name.rfind('.') {
        Some(i) if i > 0 => &name[i + 1..],
        _ => "",
    };
    content_type(ext).map(|mime| StaticResource::File(path.to_string(), mime))
}

impl WebAssets {
    /// The viewer embedded at build time.
    pub fn embedded() -> WebAssets {
        let files = embedded::FILES
            .iter()
            .map(|(path, mime, bytes)| {
                (
                    (*path).to_string(),
                    WebFile {
                        mime,
                        bytes: Cow::Borrowed(*bytes),
                    },
                )
            })
            .collect();
        WebAssets {
            index: embedded::INDEX.map(Cow::Borrowed),
            files,
            apple_touch_icon: embedded::APPLE_TOUCH_ICON.map(str::to_string),
        }
    }

    /// Bytes of the apple-touch-icon file, if the page names one that is embedded.
    pub fn apple_touch_icon_png(&self) -> Option<Vec<u8>> {
        let path = self.apple_touch_icon.as_ref()?;
        self.files.get(path).map(|f| f.bytes.to_vec())
    }
}

/// Inserts `<script>window.__polterInitialStatus=<json>;</script>` before the first `<script`,
/// escaping `<`, `>`, `&`, U+2028 and U+2029. `None` if the page is not UTF-8 or has no script.
pub fn inline_status_html(body: &[u8], status_json: &[u8]) -> Option<Vec<u8>> {
    let html = std::str::from_utf8(body).ok()?;
    let at = html.find("<script")?;
    let json = std::str::from_utf8(status_json).ok()?;
    let mut script = String::with_capacity(json.len() + 48);
    script.push_str("<script>window.__polterInitialStatus=");
    for c in json.chars() {
        match c {
            '<' => script.push_str("\\u003c"),
            '>' => script.push_str("\\u003e"),
            '&' => script.push_str("\\u0026"),
            '\u{2028}' => script.push_str("\\u2028"),
            '\u{2029}' => script.push_str("\\u2029"),
            c => script.push(c),
        }
    }
    script.push_str(";</script>");
    let mut out = String::with_capacity(html.len() + script.len());
    out.push_str(&html[..at]);
    out.push_str(&script);
    out.push_str(&html[at..]);
    Some(out.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_resources_resolve_by_path_and_extension() {
        assert_eq!(static_resource("/"), Some(StaticResource::Index));
        assert_eq!(static_resource("/display/1"), Some(StaticResource::Index));
        assert_eq!(
            static_resource("/src/main.js"),
            Some(StaticResource::File(
                "/src/main.js".into(),
                "text/javascript"
            ))
        );
        assert_eq!(static_resource("/index.html"), None);
        assert_eq!(static_resource("/Info.plist"), None);
        assert_eq!(static_resource("/.js"), None);
    }

    #[test]
    fn status_is_inlined_before_the_first_script() {
        let out = inline_status_html(
            b"<html><script>a</script><script>b</script>",
            "{\"x\":\"<&>\u{2028}\"}".as_bytes(),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "<html><script>window.__polterInitialStatus={\"x\":\"\\u003c\\u0026\\u003e\\u2028\"};</script><script>a</script><script>b</script>"
        );
        assert!(inline_status_html(b"<html></html>", b"{}").is_none());
    }

    #[test]
    fn embedded_viewer_has_no_tests_or_dot_files() {
        let web = WebAssets::embedded();
        assert!(web.files.keys().all(|p| !p.starts_with("/tests/")));
        assert!(web.files.keys().all(|p| !p.contains("/.")));
    }
}
