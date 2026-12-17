//! Builds libopus statically for Windows targets; does nothing at all on other systems.
//!
//! The source is the official Xiph release opus 1.6.1 (BSD-3-Clause, see
//! third_party/opus-COPYING), given as its release tarball:
//! - `POLTER_OPUS_SRC=<path to opus-1.6.1.tar.gz>`, or
//! - `third_party/opus-1.6.1.tar.gz` in this crate, as `scripts/fetch-opus.ps1` leaves it.
//!
//! Nothing is downloaded here. The tarball's SHA-256 must equal the value Xiph publishes in
//! https://downloads.xiph.org/releases/opus/SHA256SUMS.txt before anything is compiled.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

const VERSION: &str = "1.6.1";
const SHA256: &str = "6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=POLTER_OPUS_SRC");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let tarball = match env::var_os("POLTER_OPUS_SRC") {
        Some(path) => PathBuf::from(path),
        None => manifest
            .join("third_party")
            .join(format!("opus-{VERSION}.tar.gz")),
    };
    println!("cargo:rerun-if-changed={}", tarball.display());
    match sha256_hex(&tarball) {
        Some(hex) if hex == SHA256 => {}
        Some(hex) => panic!(
            "{} has SHA-256 {hex}, not the published {SHA256} of opus {VERSION}",
            tarball.display()
        ),
        None => panic!(
            "libopus source missing: run scripts/fetch-opus.ps1, or set POLTER_OPUS_SRC to \
             opus-{VERSION}.tar.gz from https://downloads.xiph.org/releases/opus/ \
             (SHA-256 {SHA256}); looked for {}",
            tarball.display()
        ),
    }
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let root = out.join(format!("opus-{VERSION}"));
    let marker = out.join(format!("opus-{VERSION}.extracted"));
    if !marker.exists() {
        let _ = fs::remove_dir_all(&root);
        // bsdtar ships with Windows 10 1803 and later.
        let status = Command::new("tar")
            .arg("xzf")
            .arg(&tarball)
            .arg("-C")
            .arg(&out)
            .status()
            .expect("run tar");
        assert!(status.success(), "extracting {} failed", tarball.display());
        fs::write(&marker, VERSION).expect("write marker");
    }
    compile(&root);
}

fn sha256_hex(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let digest = Sha256::digest(&bytes);
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// Source files named by the `vars` variables of a libopus `*_sources.mk` file.
fn sources(root: &Path, mk: &str, vars: &[&str]) -> Vec<PathBuf> {
    let text = fs::read_to_string(root.join(mk)).expect("read sources list");
    let joined = text.replace("\\\n", " ").replace("\\\r\n", " ");
    let mut files = Vec::new();
    for line in joined.lines() {
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if vars.contains(&name.trim()) {
            files.extend(value.split_whitespace().map(|f| root.join(f)));
        }
    }
    assert!(!files.is_empty(), "no sources found in {mk}");
    files
}

/// The portable float build: no run-time CPU detection, no SIMD files, no neural extensions.
fn compile(root: &Path) {
    let mut files = sources(root, "celt_sources.mk", &["CELT_SOURCES"]);
    files.extend(sources(
        root,
        "silk_sources.mk",
        &["SILK_SOURCES", "SILK_SOURCES_FLOAT"],
    ));
    files.extend(sources(
        root,
        "opus_sources.mk",
        &["OPUS_SOURCES", "OPUS_SOURCES_FLOAT"],
    ));
    let mut build = cc::Build::new();
    build
        .files(&files)
        .include(root.join("include"))
        .include(root.join("celt"))
        .include(root.join("silk"))
        .include(root.join("silk/float"))
        .include(root.join("src"))
        .include(root.join("dnn"))
        .define("OPUS_BUILD", None)
        .define("USE_ALLOCA", None)
        .define("HAVE_LRINT", None)
        .define("HAVE_LRINTF", None)
        .define("PACKAGE_VERSION", Some(format!("\"{VERSION}\"").as_str()))
        .opt_level(2)
        .warnings(false);
    build.compile("opus");
}
