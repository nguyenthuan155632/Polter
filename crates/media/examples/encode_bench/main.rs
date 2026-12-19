//! Encoder bench: drives the real capture pipeline (`ScreenFeed`) and `VideoEncoder` in real time
//! with deterministic synthetic screen content, then scores the decoded stream against the
//! source with ffmpeg's `ssim` and `psnr` filters.
//!
//! ```text
//! encode_bench run --out DIR [--csv PATH] [--scenes terminal,drag,video,settle]
//!     [--sizes 1920x1080,2560x1440] [--fps 60,30] [--mbps 0.5,1,2,4,8] [--codecs h264,hevc]
//!     [--tunings 'legacy;new'] [--keep]
//! encode_bench probe
//! encode_bench probe colour [DIR]
//! encode_bench probe capture
//! encode_bench colour --out DIR [--csv PATH] [--sizes 2560x1440] [--fps 60] [--mbps 2,4,8]
//!     [--variants 'LABEL=COLOUR,SOURCE[,h264][,plain][,srgb];...'] [--keep]
//! ```
//!
//! Tunings are separated by `;`. A tuning is `legacy`, `new` or `LABEL=BASE,KEY=VALUE,...` with BASE `legacy` or `new` and keys
//! `share` (live share %), `hevcll` (0/1), `speed` (speed/quality/adaptive), `qp` (text QP cap or
//! `none`), `pace` (key frame pacing, 0/1) and `priority` (text/motion).
//!
//! Per run, `DIR` holds the Annex B stream and the ffmpeg stats files; they are deleted after
//! scoring unless `--keep` is given. Sources are never stored: every picture is drawn again from
//! the scene when it is scored, and source and displayed pictures go to ffmpeg through a pipe,
//! stacked in one NV12 picture of twice the height. The displayed picture of a tick is the last
//! encoded frame submitted before the next tick, so frames the encoder dropped show as the
//! previous picture, as a viewer would see them.
//!
//! `probe` reports what VideoToolbox accepts on this machine: session creation with low-latency
//! rate control per codec, the properties each session supports, and whether quality properties
//! can be changed on a live session.
//!
//! `probe colour` encodes a short 1440p stream for every source pixel format and HEVC profile
//! of interest, with and without low-latency rate control, and reports what the encoder took
//! and what ffprobe finds in the stream (written to `DIR`). `probe capture` asks
//! ScreenCaptureKit for each pixel format and reports what it delivered; it needs screen
//! recording permission and asks for nothing without it.
//!
//! `colour` compares colour formats at equal bitrate on a scrolling document of coloured code
//! and dark gradients: whole-picture SSIM and PSNR per plane (Y, U, V) against a 10-bit 4:4:4
//! source, gradient PSNR, the bitrate, encode time and dropped frames.

#[cfg(target_os = "macos")]
mod bench;
#[cfg(target_os = "macos")]
mod colour_bench;
#[cfg(target_os = "macos")]
mod colour_probe;
#[cfg(target_os = "macos")]
mod colour_scene;
#[cfg(target_os = "macos")]
mod formats;
#[cfg(target_os = "macos")]
mod probe;
#[cfg(target_os = "macos")]
mod scenes;

#[cfg(target_os = "macos")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") if args.get(1).map(String::as_str) == Some("colour") => colour_probe::main(
            std::path::Path::new(args.get(2).map_or("colour-probe", String::as_str)),
        ),
        Some("probe") if args.get(1).map(String::as_str) == Some("capture") => {
            colour_probe::capture_main()
        }
        Some("probe") => probe::main(),
        Some("run") => bench::main(&args[1..]),
        Some("colour") => colour_bench::main(&args[1..]),
        _ => {
            eprintln!("usage: encode_bench run --out DIR [options] | encode_bench probe");
            std::process::exit(2);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {}
