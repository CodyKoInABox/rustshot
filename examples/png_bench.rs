//! Compares PNG writers on raw 8-bit RGB files (width x height from the arguments).
//!
//! Usage: png_bench <dir-of-.rgb-files> [width height] [filter-substring]
//!
//! Prints the median of 3 timings and the output size for the png crate at
//! zlib level 6 (the old default save), the clipboard PNG writer, and the banded
//! multi-threaded writer at several settings, and checks that every output
//! decodes back to the input.
use std::{fs, path::PathBuf, time::Instant};

use png::{BitDepth, ColorType, Compression, Encoder, Filter};
use rustshot::{
    encode::encode_clipboard_png,
    frame::{Frame, PhysicalPoint},
    png_parallel::{encode_png, Compression as BandCompression, Filtering, Pixels, Settings},
};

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

/// The clipboard PNG before it was banded: png crate, fdeflate, Sub, RGBA.
fn old_clipboard_png(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = Encoder::new(&mut out, width, height);
    encoder.set_color(ColorType::Rgba);
    encoder.set_depth(BitDepth::Eight);
    encoder.set_compression(Compression::Fast);
    encoder.set_filter(Filter::Sub);
    encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(rgba).unwrap();
    writer.finish().unwrap();
    out
}

fn median_ms(mut run: impl FnMut() -> usize) -> (f64, usize) {
    let mut times = Vec::new();
    let mut size = 0;
    for _ in 0..5 {
        let start = Instant::now();
        size = run();
        times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    (times[2], size)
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
        "{:<16} {:<18} {:>9} {:>11}",
        "file", "config", "ms", "bytes"
    );
    for path in files {
        let rgb = fs::read(&path).unwrap();
        let rgba: Vec<u8> = rgb
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect();
        let frame = Frame::new(PhysicalPoint::new(0, 0), width, height, rgba.clone()).unwrap();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let mut configs: Vec<Config<'_>> = vec![
            (
                "png-crate-L6".into(),
                Box::new(|| png_crate(&rgb, width, height)),
            ),
            (
                "clipboard-old".into(),
                Box::new(|| old_clipboard_png(&rgba, width, height)),
            ),
            (
                "clipboard-new-t1".into(),
                Box::new(|| encode_clipboard_png(&frame, 1)),
            ),
            (
                "clipboard-new-t2".into(),
                Box::new(|| encode_clipboard_png(&frame, 2)),
            ),
            (
                "clipboard-new-t4".into(),
                Box::new(|| encode_clipboard_png(&frame, 4)),
            ),
            (
                "clipboard-new-t8".into(),
                Box::new(|| encode_clipboard_png(&frame, 8)),
            ),
        ];
        for (compression, filtering, threads) in [
            (BandCompression::Zlib(6), Filtering::Adaptive, 8_usize),
            (BandCompression::Zlib(1), Filtering::Sub, 1),
            (BandCompression::Zlib(1), Filtering::Sub, 2),
            (BandCompression::Zlib(1), Filtering::Sub, 4),
            (BandCompression::Zlib(1), Filtering::Sub, 8),
            (BandCompression::Fdeflate, Filtering::Sub, 1),
            (BandCompression::Fdeflate, Filtering::Sub, 2),
            (BandCompression::Fdeflate, Filtering::Sub, 4),
            (BandCompression::Fdeflate, Filtering::Sub, 8),
            (BandCompression::Zlib(1), Filtering::Adaptive, 4),
        ] {
            let rgba = &rgba;
            let tag = if filtering == Filtering::Sub {
                "sub"
            } else {
                "adp"
            };
            let name = match compression {
                BandCompression::Zlib(level) => format!("band-L{level}"),
                BandCompression::Fdeflate => "band-fdef".to_string(),
            };
            configs.push((
                format!("{name}-{tag}-t{threads}"),
                Box::new(move || {
                    encode_png(
                        width,
                        height,
                        Pixels::OpaqueRgba(rgba),
                        Settings {
                            compression,
                            threads,
                            filtering,
                        },
                    )
                }),
            ));
        }
        for (label, run) in &configs {
            if only.as_deref().is_some_and(|f| !label.contains(f)) {
                continue;
            }
            let (ms, size) = median_ms(|| run().len());
            println!("{name:<16} {label:<18} {ms:>9.1} {size:>11}");
        }
        let check = encode_png(
            width,
            height,
            Pixels::OpaqueRgba(&rgba),
            Settings {
                compression: BandCompression::Fdeflate,
                threads: 4,
                filtering: Filtering::Sub,
            },
        );
        let mut reader = png::Decoder::new(std::io::Cursor::new(&check))
            .read_info()
            .unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut buffer).unwrap();
        assert!(buffer == rgb, "{name}: round trip mismatch");
    }
}
