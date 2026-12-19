//! The web viewer's files and the static route's path rules.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));
}

/// Environment variable naming a `web` folder to serve the viewer from instead of the embedded
/// copy. Files are read at every request, so a change to the viewer shows on the next reload
/// without building or restarting the host. For working on the viewer.
pub const WEB_FOLDER_VARIABLE: &str = "POLTER_WEB_DIR";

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
    /// A `web` folder read at every request in place of `index` and `files`.
    pub folder: Option<PathBuf>,
}

/// The file in `folder` a served path names. `None` for a path that would leave the folder or
/// names what the embedded viewer leaves out: dot files and `tests` and `node_modules` folders.
fn file_in_folder(folder: &Path, served: &str) -> Option<PathBuf> {
    let mut file = folder.to_path_buf();
    let mut parts = 0;
    for part in Path::new(served.strip_prefix('/')?).components() {
        let Component::Normal(name) = part else {
            return None;
        };
        let name = name.to_str()?;
        if name.starts_with('.') || name == "tests" || name == "node_modules" {
            return None;
        }
        file.push(name);
        parts += 1;
    }
    (parts > 0).then_some(file)
}

/// Which file a request path names, before looking it up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerAsset {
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
pub fn viewer_asset(path: &str) -> Option<ViewerAsset> {
    if path == "/" || path.starts_with("/display/") {
        return Some(ViewerAsset::Index);
    }
    let name = path.rsplit('/').next().unwrap_or("");
    let ext = match name.rfind('.') {
        Some(i) if i > 0 => &name[i + 1..],
        _ => "",
    };
    content_type(ext).map(|mime| ViewerAsset::File(path.to_string(), mime))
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
            folder: None,
        }
    }

    /// The embedded viewer, or the folder `named` (the value of [`WEB_FOLDER_VARIABLE`]) when
    /// it holds a page.
    pub fn embedded_or_folder(named: Option<&str>) -> WebAssets {
        let mut web = WebAssets::embedded();
        let Some(folder) = named.filter(|name| !name.is_empty()).map(PathBuf::from) else {
            return web;
        };
        if folder.join("index.html").is_file() {
            eprintln!("Serving the viewer from {}", folder.display());
            web.folder = Some(folder);
        } else {
            eprintln!(
                "{WEB_FOLDER_VARIABLE} has no index.html in {}; serving the embedded viewer",
                folder.display()
            );
        }
        web
    }

    /// The page, read from the folder when there is one.
    pub fn page(&self) -> Option<Vec<u8>> {
        match &self.folder {
            Some(folder) => std::fs::read(folder.join("index.html")).ok(),
            None => self.index.as_ref().map(|page| page.to_vec()),
        }
    }

    /// The file served at `path`, read from the folder when there is one.
    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        match &self.folder {
            Some(folder) => std::fs::read(file_in_folder(folder, path)?).ok(),
            None => self.files.get(path).map(|file| file.bytes.to_vec()),
        }
    }

    /// Bytes of the apple-touch-icon file, if the page names one that is embedded.
    pub fn apple_touch_icon_png(&self) -> Option<Vec<u8>> {
        self.file(self.apple_touch_icon.as_ref()?)
    }
}

/// Path of the hub page: what this computer shares and who is connected. Served only to
/// loopback requests, for a host that has no window of its own.
pub const HUB_PATH: &str = "/hub";

/// The hub page: a shell for the scripts under `web/src/hub/`.
pub const HUB_PAGE: &str = "<!doctype html>
<html lang=\"en\">
  <head>
    <meta charset=\"utf-8\" />
    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\" />
    <meta name=\"color-scheme\" content=\"dark\" />
    <title>Polter</title>
    <link rel=\"icon\" type=\"image/svg+xml\" href=\"/assets/polter-icon.svg\" />
    <link rel=\"stylesheet\" href=\"/src/styles/base.css\" />
    <link rel=\"stylesheet\" href=\"/src/hub/hub.css\" />
    <script type=\"module\" src=\"/src/hub/main.js\"></script>
  </head>
  <body class=\"hub\"><main id=\"hub\"></main></body>
</html>
";

/// Longest text `/api/qr` turns into a code: what the largest code holds.
pub const QR_TEXT_LIMIT: usize = polter_qr::MAX_DATA_LEN;

/// `text` as a QR code in SVG: one path of dark modules on white, with a quiet zone. `None`
/// for empty text, text over [`QR_TEXT_LIMIT`] bytes, or text the code cannot hold.
pub fn qr_svg(text: &str) -> Option<String> {
    if text.is_empty() || text.len() > QR_TEXT_LIMIT {
        return None;
    }
    let mut buf = [0u8; polter_qr::BUF_LEN];
    if !polter_qr::encode(text.as_bytes(), &mut buf) {
        return None;
    }
    let size = polter_qr::get_size(&buf);
    let side = size + 4;
    let mut path = String::new();
    for y in 0..size {
        for x in 0..size {
            if polter_qr::get_module(&buf, x, y) {
                path.push_str(&format!("M{} {}h1v1h-1z", x + 2, y + 2));
            }
        }
    }
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {side} {side}\" shape-rendering=\"crispEdges\"><rect width=\"{side}\" height=\"{side}\" fill=\"#fff\"/><path fill=\"#000\" d=\"{path}\"/></svg>"
    ))
}

/// Inserts `<script>window.__polterInitialStatus=<json>;</script>` before the first `<script`,
/// escaping `<`, `>`, `&`, U+2028 and U+2029. `None` if the page is not UTF-8 or has no script.
pub fn embed_status_json(body: &[u8], status_json: &[u8]) -> Option<Vec<u8>> {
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
        assert_eq!(viewer_asset("/"), Some(ViewerAsset::Index));
        assert_eq!(viewer_asset("/display/1"), Some(ViewerAsset::Index));
        assert_eq!(
            viewer_asset("/src/main.js"),
            Some(ViewerAsset::File("/src/main.js".into(), "text/javascript"))
        );
        assert_eq!(viewer_asset("/index.html"), None);
        assert_eq!(viewer_asset("/Info.plist"), None);
        assert_eq!(viewer_asset("/.js"), None);
    }

    #[test]
    fn status_is_inlined_before_the_first_script() {
        let out = embed_status_json(
            b"<html><script>a</script><script>b</script>",
            "{\"x\":\"<&>\u{2028}\"}".as_bytes(),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "<html><script>window.__polterInitialStatus={\"x\":\"\\u003c\\u0026\\u003e\\u2028\"};</script><script>a</script><script>b</script>"
        );
        assert!(embed_status_json(b"<html></html>", b"{}").is_none());
    }

    #[test]
    fn a_folder_serves_only_what_lies_inside_it() {
        let root = Path::new("/srv/web");
        assert_eq!(
            file_in_folder(root, "/src/main.js"),
            Some(PathBuf::from("/srv/web/src/main.js"))
        );
        assert_eq!(file_in_folder(root, "/../secret.js"), None);
        assert_eq!(file_in_folder(root, "/src/../../secret.js"), None);
        assert_eq!(file_in_folder(root, "//etc/passwd.js"), None);
        assert_eq!(file_in_folder(root, "/tests/input.test.js"), None);
        assert_eq!(file_in_folder(root, "/src/.hidden.js"), None);
        assert_eq!(file_in_folder(root, "/"), None);
        assert_eq!(file_in_folder(root, "src/main.js"), None);
    }

    #[test]
    fn a_named_folder_is_read_at_every_request() {
        let folder = std::env::temp_dir().join(format!("polter-web-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("src")).unwrap();
        assert!(WebAssets::embedded_or_folder(folder.to_str())
            .folder
            .is_none());
        std::fs::write(folder.join("index.html"), "one").unwrap();
        std::fs::write(folder.join("src/main.js"), "a").unwrap();
        let web = WebAssets::embedded_or_folder(folder.to_str());
        assert_eq!(web.page().as_deref(), Some(&b"one"[..]));
        assert_eq!(web.file("/src/main.js").as_deref(), Some(&b"a"[..]));
        std::fs::write(folder.join("index.html"), "two").unwrap();
        assert_eq!(web.page().as_deref(), Some(&b"two"[..]));
        assert_eq!(web.file("/src/gone.js"), None);
        assert!(WebAssets::embedded_or_folder(None).folder.is_none());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn a_qr_code_is_an_svg_of_bounded_text() {
        let svg = qr_svg("https://example.test:7443").unwrap();
        assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
        assert!(
            svg.contains("M2 2h1v1h-1z"),
            "the finder pattern starts at the quiet zone"
        );
        assert_eq!(qr_svg(""), None);
        assert!(qr_svg(&"a".repeat(QR_TEXT_LIMIT)).is_some());
        assert_eq!(qr_svg(&"a".repeat(QR_TEXT_LIMIT + 1)), None);
    }

    #[test]
    fn the_hub_page_loads_its_own_scripts() {
        assert!(HUB_PAGE.contains("/src/hub/main.js"));
        assert!(HUB_PAGE.contains("/src/hub/hub.css"));
    }

    #[test]
    fn embedded_viewer_has_no_tests_or_dot_files() {
        let web = WebAssets::embedded();
        assert!(web.files.keys().all(|p| !p.starts_with("/tests/")));
        assert!(web.files.keys().all(|p| !p.contains("/.")));
    }
}
