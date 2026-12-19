//! Prints the slice QP of every slice of an Annex B stream, one line per slice NAL unit:
//! `INDEX QP` (`-` when it cannot be read). The codec follows the extension (`.hevc`, `.h265`
//! or `.265` for H.265, anything else H.264).
//!
//! With `--time`, prints instead the mean time to read one frame's QP from its length-prefixed
//! units, as the encoder does for every frame.
//!
//! ```text
//! cargo run --release --example slice_qp -- stream.h264 [--time]
//! ```

use polter_media::slice_qp::{annex_b_units, SliceQpReader};

fn main() {
    let path = std::env::args().nth(1).expect("usage: slice_qp STREAM");
    let hevc = [".hevc", ".h265", ".265"].iter().any(|e| path.ends_with(e));
    let stream = std::fs::read(&path).expect("read stream");
    let mut reader = SliceQpReader::new();
    if std::env::args().any(|a| a == "--time") {
        time_frames(hevc, &stream);
        return;
    }
    let mut index = 0;
    for nal in annex_b_units(&stream) {
        let Some(&first) = nal.first() else { continue };
        let (set, slice) = if hevc {
            let t = (first >> 1) & 0x3f;
            (matches!(t, 33 | 34), t <= 9 || (16..=21).contains(&t))
        } else {
            let t = first & 0x1f;
            (matches!(t, 7 | 8), matches!(t, 1 | 5))
        };
        if set {
            reader.parameter_set(hevc, nal);
        } else if slice {
            match reader.slice(hevc, nal) {
                Some(qp) => println!("{index} {qp}"),
                None => println!("{index} -"),
            }
            index += 1;
        }
    }
}

/// Reads every slice as a length-prefixed frame, many times over, and prints the mean cost.
fn time_frames(hevc: bool, stream: &[u8]) {
    let mut reader = SliceQpReader::new();
    let mut frames = Vec::new();
    for nal in annex_b_units(stream) {
        let mut frame = (nal.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(nal);
        frames.push(frame);
    }
    let rounds = 200;
    let start = std::time::Instant::now();
    let mut read = 0usize;
    for _ in 0..rounds {
        for frame in &frames {
            if std::hint::black_box(reader.frame_length_prefixed(hevc, frame)).is_some() {
                read += 1;
            }
        }
    }
    let elapsed = start.elapsed();
    println!(
        "{} units x {rounds}: {read} QPs read, {:.0} ns per unit",
        frames.len(),
        elapsed.as_nanos() as f64 / (frames.len() * rounds) as f64
    );
}
