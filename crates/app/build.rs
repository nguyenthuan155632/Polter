//! Embeds the web viewer: walks `../../web` and writes a table of served path, content type and
//! bytes (`include_bytes!`) to `$OUT_DIR/web_assets.rs`. `tests/` folders, dot files and files
//! the static route never serves are skipped. A missing viewer yields an empty table.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// Content type of a served file extension (the static route's table).
fn content_type(ext: &str) -> Option<&'static str> {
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

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if name == "tests" || name == "node_modules" {
                continue;
            }
            walk(root, &path, out);
        } else if kind.is_file() {
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let served = format!("/{}", rel.to_string_lossy().replace('\\', "/"));
            out.push((served, path));
        }
    }
}

/// The `href` of `<link rel="apple-touch-icon" ...>` in the page, if any.
fn apple_touch_icon(html: &str) -> Option<String> {
    let mut rest = html;
    while let Some(start) = rest.find("<link") {
        let tail = &rest[start..];
        let end = tail.find('>')?;
        let tag = &tail[..end];
        if tag.contains("rel=\"apple-touch-icon\"") {
            let href = tag.split("href=\"").nth(1)?;
            return href.split('"').next().map(str::to_string);
        }
        rest = &tail[end..];
    }
    None
}

/// `CFBundleShortVersionString` of the bundle's Info.plist: the release version, which the
/// Linux binary reports as its own.
fn release_version(plist: &str) -> Option<String> {
    let after = plist
        .split("<key>CFBundleShortVersionString</key>")
        .nth(1)?;
    let value = after.split("<string>").nth(1)?.split("</string>").next()?;
    Some(value.trim().to_string())
}

fn literal(s: &str) -> String {
    format!("{s:?}")
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let web = manifest.join("../../web");
    let web = fs::canonicalize(&web).unwrap_or(web);
    let mut files = Vec::new();
    walk(&web, &web, &mut files);

    let mut code = String::new();
    code.push_str("/// Served files: (path, content type, bytes).\n");
    code.push_str("pub static FILES: &[(&str, &str, &[u8])] = &[\n");
    let mut index: Option<PathBuf> = None;
    for (served, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        if served == "/index.html" {
            index = Some(path.clone());
            continue;
        }
        let ext = served.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        let Some(mime) = content_type(ext) else {
            continue;
        };
        let _ = writeln!(
            code,
            "    ({}, {}, include_bytes!({})),",
            literal(served),
            literal(mime),
            literal(&path.to_string_lossy())
        );
    }
    code.push_str("];\n");
    match &index {
        Some(path) => {
            let _ = writeln!(
                code,
                "/// The page served at `/` and `/display/*`.\npub static INDEX: Option<&[u8]> = Some(include_bytes!({}));",
                literal(&path.to_string_lossy())
            );
        }
        None => {
            println!("cargo:warning=web/index.html is missing; the viewer is not embedded");
            code.push_str("/// The page served at `/` and `/display/*`.\npub static INDEX: Option<&[u8]> = None;\n");
        }
    }
    let icon = index
        .as_ref()
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|html| apple_touch_icon(&html));
    let _ = writeln!(
        code,
        "/// Path of the page's apple-touch-icon.\npub static APPLE_TOUCH_ICON: Option<&str> = {};",
        match icon {
            Some(p) => format!("Some({})", literal(&p)),
            None => "None".to_string(),
        }
    );
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default()).join("web_assets.rs");
    if let Err(e) = fs::write(&out, code) {
        println!("cargo:warning=cannot write {}: {e}", out.display());
    }
    let plist = manifest.join("../../packaging/Info.plist");
    println!("cargo:rerun-if-changed={}", plist.display());
    println!("cargo:rerun-if-env-changed=POLTER_VERSION");
    let version = std::env::var("POLTER_VERSION")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| {
            fs::read_to_string(&plist)
                .ok()
                .and_then(|p| release_version(&p))
        });
    if let Some(version) = version {
        println!("cargo:rustc-env=POLTER_VERSION={version}");
    }
    println!("cargo:rerun-if-changed=build.rs");
}
