//! Colour format comparisons: the colour scene through the real capture pipeline and encoder in
//! each format, scored per plane against the 4:4:4 source.
//!
//! The source of every format is the same RGB picture. Decoded pictures and the source are both
//! compared as 10-bit full-range 4:4:4 Y'CbCr (BT.709): ffmpeg converts the decoded stream as its
//! parameter sets describe it (so a wrongly signalled range shows as a collapse of the scores),
//! the source is converted here. A 4:2:0 stream therefore loses its chroma detail in the U/V
//! scores, which a subsampled reference would hide.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use polter_media::clock::monotonic_host_ns;
use polter_media::policy::rtp_timestamp_90khz_from_ns;
use polter_media::{
    ColourFormat, EncoderTuning, H264Level, H264Profile, MediaTransportSession, ProfileLevel,
    ScreenFeed, VideoEncoder,
};

use crate::bench::{mean, percentile, read_exact_or_eof, BenchTransport, Recorder};
use crate::colour_scene::ColourScene;
use crate::formats::{Format, FormatPool};

const FFMPEG: &str = "/opt/homebrew/bin/ffmpeg";
const FFPROBE: &str = "/opt/homebrew/bin/ffprobe";
const SECONDS: f64 = 6.0;

/// One format to compare: the session's colour format and the pixel format fed to it.
#[derive(Clone)]
struct Variant {
    label: String,
    colour: ColourFormat,
    source: Format,
    hevc: bool,
    /// Plain rate control instead of low-latency rate control.
    plain: bool,
    /// Tag the source pictures as sRGB.
    srgb: bool,
}

fn ycc(bits: u8, full444: bool, full_range: bool) -> Format {
    Format::Ycc {
        bits,
        full444,
        full_range,
    }
}

/// `LABEL=COLOUR,SOURCE[,h264][,plain][,srgb]`, e.g. `10bit-x420=10bit,x420`.
fn parse_variant(spec: &str) -> Variant {
    let (label, rest) = spec.split_once('=').expect("LABEL=COLOUR,SOURCE");
    let mut parts = rest.split(',');
    let colour = ColourFormat::from_name(parts.next().unwrap_or_default()).expect("colour");
    let source = match parts.next().unwrap_or_default() {
        "420v" => ycc(8, false, false),
        "420f" => ycc(8, false, true),
        "x420" => ycc(10, false, false),
        "xf20" => ycc(10, false, true),
        "444v" => ycc(8, true, false),
        "444f" => ycc(8, true, true),
        "x444" => ycc(10, true, false),
        "xf44" => ycc(10, true, true),
        "BGRA" => Format::Bgra,
        other => panic!("unknown source {other}"),
    };
    let flags: Vec<&str> = parts.collect();
    Variant {
        label: label.to_string(),
        colour,
        source,
        hevc: !flags.contains(&"h264"),
        plain: flags.contains(&"plain"),
        srgb: flags.contains(&"srgb"),
    }
}

const DEFAULT_VARIANTS: &str = "standard=standard,420v;\
    standard-plain=standard,420v,plain;\
    full=full,420f;\
    10bit=10bit,BGRA;\
    10bit-x420=10bit,x420;\
    444=444,BGRA;\
    444-xf44=444,xf44;\
    h264-standard=standard,420v,h264;\
    h264-full=full,420f,h264";

struct Config {
    out: PathBuf,
    csv: Option<PathBuf>,
    sizes: Vec<(usize, usize)>,
    fps: u32,
    mbps: Vec<f64>,
    variants: Vec<Variant>,
    keep: bool,
}

fn parse_args(args: &[String]) -> Config {
    let mut config = Config {
        out: PathBuf::new(),
        csv: None,
        sizes: vec![(2560, 1440)],
        fps: 60,
        mbps: vec![2.0, 4.0, 8.0],
        variants: DEFAULT_VARIANTS.split(';').map(parse_variant).collect(),
        keep: false,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned().unwrap_or_default();
        match arg.as_str() {
            "--out" => config.out = PathBuf::from(value()),
            "--csv" => config.csv = Some(PathBuf::from(value())),
            "--sizes" => {
                config.sizes = value()
                    .split(',')
                    .map(|s| {
                        let (w, h) = s.split_once('x').expect("WxH");
                        (w.parse().expect("width"), h.parse().expect("height"))
                    })
                    .collect()
            }
            "--fps" => config.fps = value().parse().expect("fps"),
            "--mbps" => {
                config.mbps = value()
                    .split(',')
                    .map(|s| s.parse().expect("mbps"))
                    .collect()
            }
            "--variants" => {
                config.variants = value()
                    .split(';')
                    .map(|v| parse_variant(v.trim()))
                    .collect()
            }
            "--keep" => config.keep = true,
            other => panic!("unknown argument {other}"),
        }
    }
    if config.out.as_os_str().is_empty() {
        eprintln!("--out DIR is required");
        std::process::exit(2);
    }
    config
}

/// Per-plane scores of the whole picture and of the gradient panel.
#[derive(Default)]
struct Scores {
    ssim: [f64; 3],
    psnr: [f64; 3],
    panel_ssim: f64,
    panel_psnr_y: f64,
}

struct RunResult {
    label: String,
    mbps: f64,
    scores: Scores,
    actual_mbps: f64,
    encode_ms_mean: f64,
    encode_ms_p95: f64,
    submitted: usize,
    encoded: usize,
    dropped: usize,
    stream: String,
    stats_format: String,
}

/// Mean of the per-frame values of `keys` (`Y:`, `psnr_u:`, ...) in an ffmpeg stats file.
fn stat_means(path: &Path, keys: &[&str]) -> Vec<f64> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    keys.iter()
        .map(|key| {
            let values: Vec<f64> = text
                .lines()
                .filter_map(|line| {
                    let at = line.find(&format!(" {key}"))? + key.len() + 1;
                    let value = line[at..].split_whitespace().next()?;
                    Some(if value == "inf" {
                        100.0
                    } else {
                        value.parse::<f64>().ok()?.min(100.0)
                    })
                })
                .collect();
            mean(&values)
        })
        .collect()
}

fn ffprobe_line(path: &Path) -> String {
    let out = Command::new(FFPROBE)
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=profile,pix_fmt,color_range",
            "-of",
            "compact=p=0:nk=1",
        ])
        .arg(path)
        .output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn run_one(config: &Config, scene: &ColourScene, variant: &Variant, mbps: f64) -> RunResult {
    let (w, h) = (scene.width, scene.height);
    let name = format!("colour-{w}x{h}-{}-{}-{mbps}", scene.fps, variant.label);
    let work = config.out.join(&name);
    std::fs::create_dir_all(&work).expect("work dir");
    let stream_path = work.join("stream.bin");

    // Encode in real time through the capture pipeline.
    let recorder = Arc::new(Recorder {
        file: Mutex::new(BufWriter::new(
            File::create(&stream_path).expect("stream file"),
        )),
        outputs: Mutex::new(Vec::new()),
    });
    let tuning = EncoderTuning {
        hevc_low_latency: !variant.plain,
        ..EncoderTuning::default()
    };
    let encoder = VideoEncoder::with_tuning(Some(recorder.clone()), false, tuning);
    let profile = if variant.hevc {
        ProfileLevel::HevcMainAuto
    } else {
        ProfileLevel::H264(H264Profile::High, H264Level::L5_2)
    };
    let fps = i64::from(scene.fps);
    encoder.configure_codec(variant.hevc, fps, profile);
    encoder.configure_colour(variant.colour);
    encoder.configure_bitrate(25_000_000, None, (mbps * 1_000_000.0) as i64);
    let mut pool = FormatPool::new(variant.source, w, h);
    pool.srgb_tags = variant.srgb;
    let planes = scene.planes(variant.source);
    let transport = Arc::new(BenchTransport {
        encoder: encoder.clone(),
        submissions: Mutex::new(Vec::new()),
        settle: Mutex::new(false),
        formats: Mutex::new(Vec::new()),
    });
    let feed = ScreenFeed::new(transport.clone());
    let _ = feed.update(Some(fps), None);
    feed.clear_frame_state();
    feed.viewer_painted();
    let drops = Arc::new(AtomicUsize::new(0));
    {
        let drops = drops.clone();
        let feed = feed.clone();
        transport.set_on_frame_dropped(Some(Arc::new(move || {
            drops.fetch_add(1, Ordering::SeqCst);
            feed.count_skip();
        })));
    }
    let interval = Duration::from_secs_f64(1.0 / f64::from(scene.fps));
    let ticks = (SECONDS * f64::from(scene.fps)).round() as u64;
    let mut tick_ns = Vec::with_capacity(ticks as usize);
    let mut last_state = None;
    let started = Instant::now() + Duration::from_millis(50);
    for tick in 0..ticks {
        let state = scene.state(tick);
        let picture = (last_state != Some(state)).then(|| {
            last_state = Some(state);
            pool.picture(&mut |plane, row, out| planes.fill(state, plane, row, out))
        });
        let due = started + interval * tick as u32;
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        let host_ns = monotonic_host_ns();
        tick_ns.push(host_ns);
        if let Some(picture) = picture {
            feed.accept_frame(picture, host_ns, false);
        }
    }
    std::thread::sleep(interval + Duration::from_millis(150));
    feed.stop();
    std::thread::sleep(Duration::from_millis(50));
    let snapshot = encoder.encoder_snapshot();
    let stats_format = format!(
        "{}: {}",
        snapshot.colour,
        snapshot.colour_format.unwrap_or_else(|| "?".into())
    );
    encoder.close();
    let _ = recorder.file.lock().unwrap().flush();
    let submissions = std::mem::take(&mut *transport.submissions.lock().unwrap());
    let outputs = std::mem::take(&mut *recorder.outputs.lock().unwrap());
    drop(planes);

    // The picture each tick shows: the last output submitted before the next tick.
    let by_rtp: HashMap<u32, usize> = submissions
        .iter()
        .enumerate()
        .map(|(i, s)| (rtp_timestamp_90khz_from_ns(s.mark_ns), i))
        .collect();
    let matched: Vec<(i64, Instant, Instant)> = outputs
        .iter()
        .filter_map(|o| {
            let s = &submissions[*by_rtp.get(&o.rtp)?];
            Some((s.mark_ns, s.at, o.at))
        })
        .collect();
    let interval_ns = 1_000_000_000 / fps;
    let mut displayed = Vec::with_capacity(tick_ns.len());
    let mut next = 0usize;
    for (i, &tick) in tick_ns.iter().enumerate() {
        let until = tick_ns.get(i + 1).copied().unwrap_or(tick + interval_ns);
        while next < matched.len() && matched[next].0 < until {
            next += 1;
        }
        displayed.push(next.checked_sub(1));
    }
    let scores = score(scene, variant, &stream_path, &displayed, &work);
    let stream = ffprobe_line(&stream_path);
    let total_bytes: usize = outputs.iter().map(|o| o.bytes).sum();
    let encode_ms: Vec<f64> = matched
        .iter()
        .map(|(_, submitted, out)| (*out - *submitted).as_secs_f64() * 1000.0)
        .collect();
    if !config.keep {
        let _ = std::fs::remove_dir_all(&work);
    }
    RunResult {
        label: variant.label.clone(),
        mbps,
        scores,
        actual_mbps: total_bytes as f64 * 8.0 / SECONDS / 1_000_000.0,
        encode_ms_mean: mean(&encode_ms),
        encode_ms_p95: percentile(&encode_ms, 95.0),
        submitted: submissions.len(),
        encoded: outputs.len(),
        dropped: drops.load(Ordering::SeqCst),
        stream,
        stats_format,
    }
}

/// Scores the decoded stream against the source, tick by tick.
fn score(
    scene: &ColourScene,
    variant: &Variant,
    stream_path: &Path,
    displayed: &[Option<usize>],
    work: &Path,
) -> Scores {
    let (w, h) = (scene.width, scene.height);
    let paths = ["ssim.log", "psnr.log", "panel-ssim.log", "panel-psnr.log"].map(|f| work.join(f));
    let mut decoder = Command::new(FFMPEG)
        .args(["-hide_banner", "-loglevel", "error", "-f"])
        .arg(if variant.hevc { "hevc" } else { "h264" })
        .arg("-i")
        .arg(stream_path)
        .args([
            "-vf",
            "scale=out_range=full:flags=bicubic+accurate_rnd+full_chroma_int,format=yuv444p10le",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("ffmpeg decoder");
    let panel_x = (w * 3 / 4) & !15;
    let pw = w - panel_x;
    let graph = format!(
        "[0:v]split=4[a][b][c][d];\
         [a]crop={w}:{h}:0:0[s1];[b]crop={w}:{h}:0:{h}[d1];[d1][s1]ssim=stats_file={}[o1];\
         [c]split=2[c1][c2];[c1]crop={w}:{h}:0:0[s2];[c2]crop={w}:{h}:0:{h}[d2];[d2][s2]psnr=stats_file={}[o2];\
         [d]split=4[e1][e2][e3][e4];\
         [e1]crop={pw}:{h}:{panel_x}:0[s3];[e2]crop={pw}:{h}:{panel_x}:{h}[d3];[d3][s3]ssim=stats_file={}[o3];\
         [e3]crop={pw}:{h}:{panel_x}:0[s4];[e4]crop={pw}:{h}:{panel_x}:{h}[d4];[d4][s4]psnr=stats_file={}[o4]",
        paths[0].display(),
        paths[1].display(),
        paths[2].display(),
        paths[3].display(),
    );
    let mut metric = Command::new(FFMPEG)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv444p10le",
            "-s",
        ])
        .arg(format!("{w}x{}", h * 2))
        .args([
            "-r",
            &scene.fps.to_string(),
            "-i",
            "pipe:0",
            "-filter_complex",
            &graph,
        ])
        .args([
            "-map", "[o1]", "-f", "null", "-", "-map", "[o2]", "-f", "null", "-", "-map", "[o3]",
            "-f", "null", "-", "-map", "[o4]", "-f", "null", "-",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("ffmpeg metrics");
    let mut decoded_out = decoder.stdout.take().expect("decoder stdout");
    let mut metric_in =
        BufWriter::with_capacity(1 << 24, metric.stdin.take().expect("metric stdin"));
    let plane_len = w * h * 2;
    let mut decoded = vec![0u8; plane_len * 3];
    let mut decoded_index: Option<usize> = None;
    let reference = scene.planes(Format::Reference);
    let mut source = vec![0u8; plane_len * 3];
    let mut last_state = None;
    for (tick, want) in displayed.iter().enumerate() {
        if let Some(want) = *want {
            while decoded_index.is_none_or(|i| i < want) {
                if !read_exact_or_eof(&mut decoded_out, &mut decoded) {
                    break;
                }
                decoded_index = Some(decoded_index.map_or(0, |i| i + 1));
            }
        }
        let state = scene.state(tick as u64);
        if last_state != Some(state) {
            for plane in 0..3 {
                for row in 0..h {
                    let at = plane * plane_len + row * w * 2;
                    reference.fill(state, plane, row, &mut source[at..at + w * 2]);
                }
            }
            last_state = Some(state);
        }
        let mut ok = true;
        for plane in 0..3 {
            let range = plane * plane_len..(plane + 1) * plane_len;
            ok &= metric_in.write_all(&source[range.clone()]).is_ok();
            ok &= metric_in.write_all(&decoded[range]).is_ok();
        }
        if !ok {
            break;
        }
    }
    drop(metric_in);
    let _ = metric.wait();
    drop(decoded_out);
    let _ = decoder.kill();
    let _ = decoder.wait();
    let ssim = stat_means(&paths[0], &["Y:", "U:", "V:"]);
    let psnr = stat_means(&paths[1], &["psnr_y:", "psnr_u:", "psnr_v:"]);
    Scores {
        ssim: [ssim[0], ssim[1], ssim[2]],
        psnr: [psnr[0], psnr[1], psnr[2]],
        panel_ssim: stat_means(&paths[2], &["All:"])[0],
        panel_psnr_y: stat_means(&paths[3], &["psnr_y:"])[0],
    }
}

const CSV_HEADER: &str = "variant,target_mbps,ssim_y,ssim_u,ssim_v,psnr_y,psnr_u,psnr_v,panel_ssim,panel_psnr_y,actual_mbps,encode_ms_mean,encode_ms_p95,submitted,encoded,dropped,stream,stats_format";

fn line(r: &RunResult, sep: char) -> String {
    let s = &r.scores;
    let fields = [
        r.label.clone(),
        format!("{}", r.mbps),
        format!("{:.4}", s.ssim[0]),
        format!("{:.4}", s.ssim[1]),
        format!("{:.4}", s.ssim[2]),
        format!("{:.2}", s.psnr[0]),
        format!("{:.2}", s.psnr[1]),
        format!("{:.2}", s.psnr[2]),
        format!("{:.4}", s.panel_ssim),
        format!("{:.2}", s.panel_psnr_y),
        format!("{:.2}", r.actual_mbps),
        format!("{:.2}", r.encode_ms_mean),
        format!("{:.2}", r.encode_ms_p95),
        format!("{}", r.submitted),
        format!("{}", r.encoded),
        format!("{}", r.dropped),
        r.stream.replace(',', ";").replace('|', "/"),
        r.stats_format.replace(',', ""),
    ];
    fields.join(&sep.to_string())
}

pub fn main(args: &[String]) {
    let config = parse_args(args);
    std::fs::create_dir_all(&config.out).expect("out dir");
    let mut csv = config.csv.as_ref().map(|path| {
        let mut file = BufWriter::new(File::create(path).expect("csv file"));
        let _ = writeln!(file, "{CSV_HEADER}");
        file
    });
    println!("{}", CSV_HEADER.replace(',', "\t"));
    for &(w, h) in &config.sizes {
        let scene = ColourScene::new(w, h, config.fps);
        // The first session of a process encodes slower and worse; it is run once and not
        // reported.
        if let (Some(variant), Some(&mbps)) = (config.variants.first(), config.mbps.first()) {
            let _ = run_one(&config, &scene, variant, mbps);
        }
        for &mbps in &config.mbps {
            for variant in &config.variants {
                let result = run_one(&config, &scene, variant, mbps);
                println!("{}", line(&result, '\t'));
                if let Some(csv) = csv.as_mut() {
                    let _ = writeln!(csv, "{}", line(&result, ','));
                    let _ = csv.flush();
                }
            }
        }
    }
}
