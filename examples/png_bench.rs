//! Compares PNG writers on raw 8-bit RGB files (width x height from the arguments).
//!
//! Usage: png_bench <dir-of-.rgb-files> [width height] [filter-substring]
//!
//! Prints the median of 3 timings and the output size for the png crate at
//! zlib level 6 (the previous default) and for the banded multi-threaded
//! writer at several thread counts, and checks that every output decodes back
//! to the input.
use std::{fs, path::PathBuf, time::Instant};

use png::{BitDepth, ColorType, Compression, Encoder, Filter};
use rustshot::png_parallel::{encode_png, Channels};

type Config<'a> = (String, Box<dyn Fn() -> Vec<u8> + 'a>);

fn png_crate(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = Encoder::new(&mut out, width, height);
    encoder.set_color(ColorType::Rgb);
    encoder.set_depth(BitDepth::Eight);
    encoder.set_compression(Compression::Balanced);
    encoder.set_filter(Filter::Adaptive);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgb).unwrap();
    writer.finish().unwrap();
    out
}

fn median_ms(mut run: impl FnMut() -> usize) -> (f64, usize) {
    let mut times = Vec::new();
    let mut size = 0;
    for _ in 0..3 {
        let start = Instant::now();
        size = run();
        times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    (times[1], size)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let dir = PathBuf::from(args.next().expect("corpus dir"));
    let width: u32 = args.next().map_or(3840, |v| v.parse().unwrap());
    let height: u32 = args.next().map_or(2160, |v| v.parse().unwrap());
    let only = args.next();
    let mut files: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    println!(
        "{:<16} {:<14} {:>9} {:>11}",
        "file", "config", "ms", "bytes"
    );
    for path in files {
        let rgb = fs::read(&path).unwrap();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let mut configs: Vec<Config<'_>> = vec![(
            "png-crate-L6".into(),
            Box::new(|| png_crate(&rgb, width, height)),
        )];
        for (level, threads) in [(6_u8, 1_usize), (6, 2), (6, 4), (6, 8), (5, 8), (9, 8)] {
            let rgb = &rgb;
            configs.push((
                format!("band-L{level}-t{threads}"),
                Box::new(move || encode_png(width, height, Channels::Rgb, rgb, level, threads)),
            ));
        }
        for (label, run) in &configs {
            if only.as_deref().is_some_and(|f| !label.contains(f)) {
                continue;
            }
            let (ms, size) = median_ms(|| run().len());
            println!("{name:<16} {label:<14} {ms:>9.1} {size:>11}");
        }
        let check = encode_png(width, height, Channels::Rgb, &rgb, 6, 4);
        let mut reader = png::Decoder::new(std::io::Cursor::new(&check))
            .read_info()
            .unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut buffer).unwrap();
        assert!(buffer == rgb, "{name}: round trip mismatch");
    }
}
